//! D06 bot archive, retirement, inspection, resumable domain cleaners and D14 OSS object cleanup.
use super::*;
use crate::domains::attachments::oss::Oss;
use core_domain::{
    CoreError, Result,
    domains::{attachments as files, bots},
};
use core_store::{
    domains::{
        attachments::AttachmentLifecycle,
        bots::{Cleaners, DomainCleaner},
        feishu::FeishuCleanup,
        library::LibraryCleanup,
        memory::MemoryCleanup,
    },
    postgres::PgWrite,
};
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn inspect(tx: &mut PgWrite, bot: &str) -> Result<bots::Impact> {
    tx.inspect_bot(bot).await
}

pub(super) async fn retire(
    tx: &mut PgWrite,
    bot: &str,
    operation: &str,
    replacement: Option<&str>,
) -> Result<()> {
    tx.retire_bot_links(bot, operation, replacement).await
}

pub(super) async fn retained(tx: &mut PgWrite, record: &files::Record) -> Result<bool> {
    tx.attachment_retained(record).await
}

pub(super) fn cleaners(links: Arc<adapters::Links>) -> Result<Cleaners> {
    let mut owners = std::collections::BTreeSet::new();
    let mut phase = bots::Phase::References;
    loop {
        owners.extend(phase.owners().iter().copied());
        if phase == bots::Phase::Finish {
            break;
        }
        phase = bots::Phase::parse(phase.next())?;
    }
    Cleaners::new(owners.into_iter().map(|owner| {
        if owner == bots::CleanupOwner::D19 {
            return FeishuCleanup::registration();
        }
        if owner == bots::CleanupOwner::D26 {
            return LibraryCleanup::registration();
        }
        if owner == bots::CleanupOwner::D27 {
            return MemoryCleanup::registration();
        }
        let cleaner: Arc<dyn bots::Cleaner<PgWrite>> = match owner {
            bots::CleanupOwner::D14 => Arc::new(AttachmentLifecycle::new(links.clone())),
            other => Arc::new(DomainCleaner(other)),
        };
        (owner, cleaner)
    }))
}

pub(super) struct BotObjects {
    oss: Option<Arc<Oss>>,
}

impl BotObjects {
    pub(super) fn new(oss: Option<Arc<Oss>>) -> Self {
        Self { oss }
    }
}

pub(super) fn objects(workspace_core: Option<&str>) -> Result<Arc<dyn bots::Objects>> {
    let oss = match workspace_core {
        Some(core) => Oss::from_environment(core)?.map(Arc::new),
        None if std::env::var("NEX_ATTACHMENT_STORAGE").as_deref() == Ok("oss") => {
            return Err(CoreError::MissingService);
        }
        None => None,
    };
    Ok(Arc::new(BotObjects::new(oss)))
}

impl bots::Objects for BotObjects {
    fn delete<'a>(&'a self, key: &'a str, _: &'a str, _: Uuid) -> bots::Pending<'a, bots::Deleted> {
        Box::pin(async move {
            let Some(oss) = &self.oss else {
                return Err(CoreError::MissingService);
            };
            Ok(match oss.delete(key).await {
                Ok(200 | 204 | 404) => bots::Deleted::Confirmed,
                Ok(_) | Err(_) => bots::Deleted::Unknown,
            })
        })
    }

    fn check_delete<'a>(
        &'a self,
        key: &'a str,
        _: &'a str,
        _: Uuid,
    ) -> bots::Pending<'a, bots::Deleted> {
        Box::pin(async move {
            let Some(oss) = &self.oss else {
                return Err(CoreError::MissingService);
            };
            Ok(match oss.exists(key).await {
                Ok(true) => bots::Deleted::Present,
                Ok(false) => bots::Deleted::Confirmed,
                Err(_) => bots::Deleted::Unknown,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::identity::{EdgeEndpoint, WorkspaceAuth};
    use axum::{Router, http::StatusCode, routing::delete};
    use core_domain::{
        access::{
            Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification,
            WorkspaceContext,
        },
        domains::{
            bots::{Action, Links as _, Objects as _},
            identity::{Key, random},
        },
        legacy_crypto::WorkspaceCipher,
        ports::{Authorize, Call},
    };
    use core_store::{
        Store, WriteTx,
        domains::identity::protection::ProtectionLog,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    struct OwnerVerifier(Uuid);
    impl GrantVerifier for OwnerVerifier {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "owner-sess".into(),
                    version: 1,
                }),
            ))
        }
    }

    async fn owner_ctx(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "POST /fixture".into(),
            session_id: Some("owner-sess".into()),
            session_version: Some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "test".into(),
        })
        .unwrap();
        OwnerVerifier(wid)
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

    async fn build_links(
        db: &Database,
        store: &core_store::postgres::PgStore,
    ) -> Arc<adapters::Links> {
        let auth = Arc::new(WorkspaceAuth {
            store: store.clone(),
            wid: db.wid,
            epoch: 1,
            incoming: Key::new(&random::<32>().unwrap()).unwrap(),
            outgoing: Key::new(&random::<32>().unwrap()).unwrap(),
            endpoint: EdgeEndpoint::Loopback("127.0.0.1:1".parse().unwrap()),
        });
        let cipher = Arc::new(WorkspaceCipher::from_root(&[9; 32], None).unwrap());
        Arc::new(
            adapters::Links::new(auth, "http://127.0.0.1:1".into(), cipher, store.clone()).unwrap(),
        )
    }

    fn open_journal(db: &Database) -> (std::path::PathBuf, ProtectionLog) {
        let dir = std::env::temp_dir().join(format!("d06-compose-{}", Uuid::new_v4()));
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let log = ProtectionLog::open_workspace(&dir, db.cut, db.wid).unwrap();
        (dir, log)
    }

    #[tokio::test]
    async fn archive_uses_runtime_archive_peer_and_inspect_reports_blockers() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let ws = Arc::new(core_store::domains::runtime::bridge::Workspace {
                bots: links.clone(),
                tools: Arc::new(super::super::tools::Registry::new().unwrap()),
                origin: "http://127.0.0.1:1".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&[9; 32], None).unwrap()),
                vault: Arc::new(core_domain::domains::vault::VaultKey::from_root(&[9; 32], None).unwrap()),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            });
            links.runtime.set(Arc::downgrade(&ws)).unwrap();
            let (dir, log) = open_journal(&db);
            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                   VALUES(app.current_wid(),'owner-sess','personal','local-owner','local',9007199254740991,1);
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                   (app.current_wid(),'b1','personal','local-owner','active','主助手',1),
                   (app.current_wid(),'b2','personal','local-owner','active','备选助手',1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                   (app.current_wid(),'b1','local-owner',0,2),
                   (app.current_wid(),'b2','local-owner',0,1);
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                   VALUES(app.current_wid(),'c1','b1','local-owner','open','话题');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                   VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',1,9007199254740991);
                 UPDATE app.inbox SET active_task_id='t1' WHERE wid=app.current_wid() AND bot_id='b1';
                 INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
                   VALUES(app.current_wid(),'m1','b1','local-owner',1,'user','message','s1','排队消息',1,'c1');
                 INSERT INTO app.agent_topics(wid,conversation_id,bot_id,source_context,created_at)
                   VALUES(app.current_wid(),'c1','b1','{}',1);
                 INSERT INTO app.agent_topic_inputs(wid,bot_id,conversation_id,client_id,message_id,content,status,created_at)
                   VALUES(app.current_wid(),'b1','c1','cli-1','m1','排队消息','pending',1);
                 INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
                   VALUES(app.current_wid(),'rt1','b1','巡检','检查','interval',60000,'UTC',1,100,1,1,'monitor');
                 INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
                   VALUES(app.current_wid(),'occ1','rt1',1,100,'pending',1,'巡检','检查','monitor','schedule',0,1);
                 INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
                   VALUES(app.current_wid(),'j1','b1','c1','后台任务','{}','job:1',1);
                 INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id)
                   VALUES(app.current_wid(),'g1','群','{}',1,0,0,1,'b1');
                 INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES
                   (app.current_wid(),'g1','b1',1,1),
                   (app.current_wid(),'g1','b2',2,0);
                 INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,team_runs_json)
                   VALUES(app.current_wid(),'disp1','b1','dev:pi:1','派活','running',10,1,1,'[]');",
            )
            .await;

            // 1. Inspect detects pending topic input and active routine; archive rejects while open task exists.
            let history = store.read(&ctx).await.unwrap().bot_preview_history("b1").await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let impact = links.inspect(&mut tx, "b1").await.unwrap();
            assert_eq!(impact.pending, 1);
            assert_eq!(impact.routines, 1);
            let access = links.authorize(&mut tx, Action::Preview, Some("b1")).await.unwrap();
            let preview = tx.preview_bot(links.as_ref(), &access, "archive", "b1", history).await.unwrap();
            assert!(preview.blocked);
            assert!(preview.stoppable);
            assert!(tx.archive_bot(links.as_ref(), &log, "b1", &json!({"version": 1}), "arch-fail").await.is_err());

            // 2. Once open task ends, archive_bot invokes codex-31's archive_peer (retires group lead, cancels dispatch, stops jobs & routines).
            drop(tx);
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.tasks SET status='succeeded', ended_at=2 WHERE wid=app.current_wid() AND id='t1'",
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.archive_bot(links.as_ref(), &log, "b1", &json!({"version": 1}), "arch-ok").await.unwrap();
            tx.commit().await.unwrap();

            let (bot_status, disp_status, job_stopped, rt_enabled, occ_status, group_lead): (
                String,
                String,
                bool,
                i64,
                String,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT
                    (SELECT status FROM app.bots WHERE wid=$1 AND id='b1'),
                    (SELECT status FROM app.bot_cli_dispatches WHERE wid=$1 AND id='disp1'),
                    (SELECT stopped_at IS NOT NULL FROM app.agent_jobs WHERE wid=$1 AND id='j1'),
                    (SELECT enabled FROM app.agent_routines WHERE wid=$1 AND id='rt1'),
                    (SELECT status FROM app.routine_occurrences WHERE wid=$1 AND id='occ1'),
                    (SELECT lead_bot_id FROM app.native_groups WHERE wid=$1 AND id='g1')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(bot_status, "archived");
            assert_eq!(disp_status, "cancelled");
            assert!(job_stopped);
            assert_eq!(rt_enabled, 0);
            assert_eq!(occ_status, "cancelled");
            assert_eq!(group_lead.as_deref(), Some("b2"));
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    #[tokio::test]
    async fn retire_delete_resumes_across_takeover_and_completes_d14_d19_d26_d27_cleanup() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let (dir, log) = open_journal(&db);
            let digest = "c".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                       VALUES(app.current_wid(),'owner-sess','personal','local-owner','local',9007199254740991,1);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                       (app.current_wid(),'b-del','personal','local-owner','active','待删助手',1),
                       (app.current_wid(),'b-keep','personal','local-owner','active','留存助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                       (app.current_wid(),'b-del','local-owner',0,2),
                       (app.current_wid(),'b-keep','local-owner',0,1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                       VALUES(app.current_wid(),'conv-1','b-del','local-owner','open','私密话题');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,result_summary,created_at,deadline_at,ended_at)
                       VALUES(app.current_wid(),'task-1','b-del','local-owner','conv-1','succeeded','敏感目标','敏感摘要',1,100,2);
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs-1','personal','local-owner','conv-1','b-del','k','1','1','active',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                       VALUES(app.current_wid(),'run-1','task-1','personal','local-owner','conv-1','b-del','rs-1',1,'w','m',1,'m','ended',1,2);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,created_at)
                       VALUES(app.current_wid(),'tc-1','task-1','run-1','personal','local-owner','conv-1','b-del','rs-1','e1','p1','web.fetch','1','connector','c','{{\"secret\":1}}','{{\"raw\":1}}','{digest}','succeeded','{{\"out\":1}}','{digest}',1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id,conversation_id)
                       VALUES(app.current_wid(),'msg-1','b-del','local-owner',1,'user','message','src-1','敏感消息',1,'task-1','conv-1');
                     INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at,message_id) VALUES
                       (app.current_wid(),'att-priv','a.txt','text/plain',4,'b-del','owner-sess',1,'msg-1'),
                       (app.current_wid(),'att-todo','b.txt','text/plain',4,'b-del','owner-sess',1,'msg-1');
                     INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES
                       (app.current_wid(),'att-priv','enc-1'),
                       (app.current_wid(),'att-todo','enc-2');
                     INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
                       VALUES(app.current_wid(),'todo-1','personal','local-owner','保留待办','b-del','普通','todo',1,1);
                     INSERT INTO app.todo_attachments(wid,todo_id,attachment_id,sort_order,created_at)
                       VALUES(app.current_wid(),'todo-1','att-todo',0,1);
                     INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
                       VALUES(app.current_wid(),'rt-del','b-del','日报','写日报','interval',60000,'UTC',1,100,1,1,'report');
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,todo_id,title,brief_json,source_key,created_at)
                       VALUES(app.current_wid(),'job-del','b-del','conv-1','todo-1','作业','{{}}','job-del',1);
                     INSERT INTO app.agent_approval_settings(wid,bot_id,mode,version)
                       VALUES(app.current_wid(),'b-del','standard',1);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,enabled,created_at) VALUES
                       (app.current_wid(),'f-conn','飞书','','http','feishu',1,1);
                     INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,created_at)
                       VALUES(app.current_wid(),'f-conn','fa-1','feishu','sec','b-del',1);
                     INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,status,version,created_at,updated_at) VALUES
                       (app.current_wid(),'kb-1','personal','local-owner','notes','笔记','描述','bot','b-del','active',1,1,1),
                       (app.current_wid(),'kb-shared','personal','local-owner','shared','共享书','描述','workspace','b-del','active',1,1,1);"
                ),
            )
            .await;

            // Preview + execute delete.
            let history = store.read(&ctx).await.unwrap().bot_preview_history("b-del").await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let access = links.authorize(&mut tx, Action::Preview, Some("b-del")).await.unwrap();
            let preview = tx.preview_bot(links.as_ref(), &access, "delete", "b-del", history).await.unwrap();
            assert!(!preview.blocked);
            let op = tx.execute_bot(links.as_ref(), &log, "del-op-1", &preview.preview_id, None).await.unwrap();
            assert_eq!(op.status, "cleaning");
            tx.commit().await.unwrap();

            // Drive resumable cleanup across a lease takeover through production cleaners
            // (D27 MemoryCleanup, D14 AttachmentLifecycle, D26 LibraryCleanup, and D19 FeishuCleanup).
            let cleaners1 = cleaners(links.clone()).unwrap();
            for _ in 0..4 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let work = tx.next_cleanup().await.unwrap().expect("in progress");
                tx.clean_bot(&cleaners1, &work).await.unwrap();
                tx.commit().await.unwrap();
            }

            sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
                .bind(db.wid)
                .execute(&db.admin)
                .await
                .unwrap();
            let store2 = db.fresh_store().await;
            let fence2 = ctx.claim(&store2, &call()).await.unwrap();
            let links2 = build_links(&db, &store2).await;
            let cleaners2 = cleaners(links2.clone()).unwrap();
            for _ in 0..40 {
                let mut tx = store2.write(&ctx, &fence2).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                tx.clean_bot(&cleaners2, &work).await.unwrap();
                tx.commit().await.unwrap();
            }

            let done = store2
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("del-op-1", links2.as_ref())
                .await
                .unwrap();
            assert_eq!(done.status, "completed");
            type CleanupSummary = (
                bool,
                Option<String>,
                i64,
                Option<String>,
                String,
                String,
                String,
                Option<String>,
                bool,
            );
            let (
                priv_exists,
                todo_att_bot,
                retained_rows,
                todo_bot,
                kb_status,
                kb_title,
                shared_status,
                shared_bot,
                feishu_exists,
            ): CleanupSummary = sqlx::query_as(
                "SELECT
                    EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND id='att-priv'),
                    (SELECT bot_id FROM app.chat_attachments WHERE wid=$1 AND id='att-todo'),
                    (SELECT count(*) FROM app.attachment_retained WHERE wid=$1 AND attachment_id='att-todo'),
                    (SELECT bot_id FROM app.todos WHERE wid=$1 AND id='todo-1'),
                    (SELECT status FROM app.kb_books WHERE wid=$1 AND id='kb-1'),
                    (SELECT title FROM app.kb_books WHERE wid=$1 AND id='kb-1'),
                    (SELECT status FROM app.kb_books WHERE wid=$1 AND id='kb-shared'),
                    (SELECT bot_id FROM app.kb_books WHERE wid=$1 AND id='kb-shared'),
                    EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND bot_id='b-del')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!priv_exists);
            assert!(todo_att_bot.is_none());
            assert_eq!(retained_rows, 1);
            assert!(todo_bot.is_none());
            assert_eq!(kb_status, "deleted");
            assert_eq!(kb_title, "[已遗忘]");
            assert_eq!(shared_status, "active");
            assert!(shared_bot.is_none());
            assert!(!feishu_exists);
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    #[tokio::test]
    async fn objects_delete_and_check_delete_fail_closed_and_never_retry() {
        // Unconfigured OSS returns MissingService, never fake Confirmed.
        let unconfigured = BotObjects::new(None);
        assert_eq!(
            unconfigured.delete("k", "op", Uuid::new_v4()).await.err(),
            Some(CoreError::MissingService)
        );
        assert_eq!(
            unconfigured
                .check_delete("k", "op", Uuid::new_v4())
                .await
                .err(),
            Some(CoreError::MissingService)
        );

        let deletes = Arc::new(AtomicUsize::new(0));
        let deletes_srv = deletes.clone();
        let app = Router::new().route(
            "/{*path}",
            delete(move || {
                let n = deletes_srv.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        StatusCode::INTERNAL_SERVER_ERROR
                    } else {
                        StatusCode::NO_CONTENT
                    }
                }
            })
            .head(|| async { StatusCode::OK }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut oss = Oss::new(
            "core-1",
            "oss-cn-hangzhou.aliyuncs.com",
            "bucket-test".into(),
            "ak".into(),
            "sk".into(),
        )
        .unwrap();
        crate::domains::attachments::oss::localhost(&mut oss, addr);
        let key = oss.key("a1b2").unwrap();
        let objects = BotObjects::new(Some(Arc::new(oss)));

        // First DELETE hits HTTP 500 -> Unknown with exactly 1 request (no auto-retry).
        assert!(
            objects.delete(&key, "op", Uuid::new_v4()).await.unwrap() == bots::Deleted::Unknown
        );
        assert_eq!(deletes.load(Ordering::SeqCst), 1);

        // Read-only HEAD 200 -> Present.
        assert!(
            objects
                .check_delete(&key, "op", Uuid::new_v4())
                .await
                .unwrap()
                == bots::Deleted::Present
        );

        // Explicit second DELETE hits HTTP 204 -> Confirmed.
        assert!(
            objects.delete(&key, "op", Uuid::new_v4()).await.unwrap() == bots::Deleted::Confirmed
        );
        server.abort();
    }

    #[tokio::test]
    async fn retained_protects_live_bot_references_and_releases_deleted_bot_private_files() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let recent = core_domain::domains::sync_push::now_ms();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                       (app.current_wid(),'live','personal','local-owner','active','活跃助手',1),
                       (app.current_wid(),'dead','personal','local-owner','active','已删助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                       (app.current_wid(),'live','local-owner',0,3),
                       (app.current_wid(),'dead','local-owner',0,2);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-live','live','local-owner','open','活跃'),
                       (app.current_wid(),'c-dead','dead','local-owner','open','已删');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-live','live','local-owner','c-live','succeeded',1,100,2),
                       (app.current_wid(),'t-for','live','local-owner','c-live','succeeded',1,100,2),
                       (app.current_wid(),'t-dead','dead','local-owner','c-dead','succeeded',1,100,2);
                     INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t-for');
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms) VALUES
                       (app.current_wid(),'m-live','live','local-owner',1,'user','message','k1','[a](/api/attachments/a-live-msg)','t-live',{recent}),
                       (app.current_wid(),'m-dead','dead','local-owner',1,'user','message','k2','[a](/api/attachments/a-dead-msg)','t-dead',{recent});
                     INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at) VALUES
                       (app.current_wid(),'tr-live','c-live','t-live','assistant','![img](/api/attachments/a-live-tr)','image:1',{recent}),
                       (app.current_wid(),'tr-vis','c-live','t-live','assistant','{{\"image\":\"/api/attachments/a-live-job\"}}','visual:1',{recent}),
                       (app.current_wid(),'tr-for','c-live','t-for','assistant','![img](/api/attachments/a-live-for)','image:2',{recent}),
                       (app.current_wid(),'tr-cross','c-live','t-live','assistant','![img](/api/attachments/a-dead-cross)','image:3',{recent}),
                       (app.current_wid(),'tr-nosess','c-live','t-live','assistant','![img](/api/attachments/a-nosess-tr)','image:5',{recent}),
                       (app.current_wid(),'tr-dead','c-dead','t-dead','assistant','![img](/api/attachments/a-dead-tr)','image:4',{recent});
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at) VALUES
                       (app.current_wid(),'j-live','live','c-live','作业','{{}}','job:live',1),
                       (app.current_wid(),'j-dead','dead','c-dead','旧作业','{{}}','job:dead',1);
                     INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,created_at) VALUES
                       (app.current_wid(),'jr-live','j-live','t-live','ready','详见 /api/attachments/a-live-rep',0,1),
                       (app.current_wid(),'jr-dead','j-dead','t-dead','ready','详见 /api/attachments/a-dead-rep',0,1);
                     INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,result_text,created_at,updated_at) VALUES
                       (app.current_wid(),'d-live','live','dev:pi:1','cli','accepted',1,'截图 /api/attachments/a-live-cli',1,1),
                       (app.current_wid(),'d-dead','dead','dev:pi:2','cli','accepted',1,'截图 /api/attachments/a-dead-cli',1,1);
                     INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at) VALUES
                       (app.current_wid(),'td1','personal','local-owner','待办','live','普通','todo',1,1);
                     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level) VALUES
                       (app.current_wid(),'doc1','personal','local-owner','bot','live','活跃记忆文档','memory/doc1',repeat('a',64),'{{}}','active',1,1,'L3'),
                       (app.current_wid(),'doc2','personal','local-owner','workspace',NULL,'共享记忆文档','memory/doc2',repeat('b',64),'{{}}','active',1,1,'L1'),
                       (app.current_wid(),'doc-dead-priv','personal','local-owner','bot','dead','已删助手私有文档','memory/doc-dead-priv',repeat('c',64),'{{}}','active',1,1,'L3');
                     INSERT INTO app.memory_content(wid,document_id,content) VALUES
                       (app.current_wid(),'doc1','活跃引用 /api/attachments/a-live-mem'),
                       (app.current_wid(),'doc2','共享引用 /api/attachments/a-dead-mem'),
                       (app.current_wid(),'doc-dead-priv','私有引用 /api/attachments/a-dead-priv-mem');
                     INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                       (app.current_wid(),'a-live-msg','live','s1','a.png','image/png',1,1,'m-live'),
                       (app.current_wid(),'a-live-tr','live','s1','b.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-job','live','s1','c.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-rep','live','s1','d.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-cli','live','s1','e.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-recent','live','s1','f.png','image/png',1,{recent},NULL),
                       (app.current_wid(),'a-live-mem','live','memory:doc1','g.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-mem-unref','live','memory:doc1','g2.png','image/png',1,{recent},NULL),
                       (app.current_wid(),'a-live-expired','live','s1','h.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-live-for','live','s1','i.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-nosess-exp','live','','ns1.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-nosess-new','live','','ns2.png','image/png',1,{recent},NULL),
                       (app.current_wid(),'a-nosess-tr','live','','ns3.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-cli-obj','live','s1','obj.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-msg','dead','s1','j.png','image/png',1,{recent},'m-dead'),
                       (app.current_wid(),'a-dead-recent','dead','s1','k.png','image/png',1,{recent},NULL),
                       (app.current_wid(),'a-dead-tr','dead','s1','l.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-rep','dead','s1','m.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-cli','dead','s1','n.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-todo','dead','s1','o.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-mem','dead','memory:doc2','p.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-priv-mem','dead','memory:doc-dead-priv','p2.png','image/png',1,1,NULL),
                       (app.current_wid(),'a-dead-cross','dead','s1','q.png','image/png',1,1,NULL);
                     INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash) VALUES
                       (app.current_wid(),'a-cli-obj','shared/cli-obj',repeat('a',64));
                     INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,object_key,created_at) VALUES
                       (app.current_wid(),'ci-1','dev1','http://127.0.0.1:1','image/png',1,'enc','shared/cli-obj',1);
                     INSERT INTO app.todo_attachments(wid,todo_id,attachment_id,sort_order,created_at) VALUES
                       (app.current_wid(),'td1','a-dead-todo',0,1);
                     UPDATE app.bots SET status='deleted' WHERE wid=app.current_wid() AND id='dead';
                     INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase,page_cursor) VALUES
                       (app.current_wid(),'op-ret','pv-ret','dead',1,'attachments','');"
                ),
            )
            .await;

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            for (id, expected) in [
                // Active bot references are retained; expired unbound, unreferenced memory, & forgotten are released.
                ("a-live-msg", true),
                ("a-live-tr", true),
                ("a-live-job", true),
                ("a-live-rep", true),
                ("a-live-cli", true),
                ("a-live-recent", true),
                ("a-live-mem", true),
                ("a-live-mem-unref", false),
                ("a-live-expired", false),
                ("a-live-for", false),
                // Sessionless unbound drafts follow expiry + reference checks rather than unconditional retention.
                ("a-nosess-exp", false),
                ("a-nosess-new", true),
                ("a-nosess-tr", true),
                // Shared cli_agent_images object key is protected by cli_object, not by retaining the whole row.
                ("a-cli-obj", false),
                // Deleted bot's own private files (message, recent upload, own transcript/job/CLI/private memory) are released.
                ("a-dead-msg", false),
                ("a-dead-recent", false),
                ("a-dead-tr", false),
                ("a-dead-rep", false),
                ("a-dead-cli", false),
                ("a-dead-priv-mem", false),
                // Deleted bot files still anchored by live todo, surviving workspace memory, or another live bot stay retained.
                ("a-dead-todo", true),
                ("a-dead-mem", true),
                ("a-dead-cross", true),
            ] {
                let row = tx.attachment(id).await.unwrap().unwrap();
                assert_eq!(retained(&mut tx, &row).await.unwrap(), expected, "{id}");
            }
            assert!(tx.cli_object("shared/cli-obj").await.unwrap());
            tx.commit().await.unwrap();

            // End-to-end D14 AttachmentLifecycle::clean via clean_bot removes dead bot's 6
            // private files and detaches/retains only the 3 surviving anchored files.
            let links = build_links(&db, &store).await;
            let cleaners = cleaners(links).unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let work = tx.next_cleanup().await.unwrap().expect("attachments phase");
            tx.clean_bot(&cleaners, &work).await.unwrap();
            tx.commit().await.unwrap();
            let next_phase: String = sqlx::query_scalar(
                "SELECT phase FROM app.bot_lifecycle_operations WHERE wid=$1 AND id='op-ret'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(next_phase, "tasks");

            let remaining: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM app.chat_attachments WHERE wid=$1 AND id LIKE 'a-dead-%' ORDER BY id",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(
                remaining,
                vec![
                    "a-dead-cross".to_owned(),
                    "a-dead-mem".to_owned(),
                    "a-dead-todo".to_owned()
                ]
            );
            let detached: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.attachment_retained WHERE wid=$1 AND operation_id='op-ret'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(detached, 3);
        })
        .await;
    }

    #[tokio::test]
    async fn reset_memory_preserves_enabled_routines_pending_occurrences_and_group_membership() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let (dir, log) = open_journal(&db);
            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                   VALUES(app.current_wid(),'owner-sess','personal','local-owner','local',9007199254740991,1);
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,instructions,version) VALUES
                   (app.current_wid(),'b-reset','personal','local-owner','active','周报助手','整理周报',1),
                   (app.current_wid(),'b-peer','personal','local-owner','active','同伴助手','',1);
                 INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
                   VALUES(app.current_wid(),'b-reset','personal','local-owner','{}','ask',1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                   (app.current_wid(),'b-reset','local-owner',0,1),
                   (app.current_wid(),'b-peer','local-owner',0,1);
                 INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
                   VALUES(app.current_wid(),'rt-on','b-reset','每日汇总','汇报今日要点','interval',3600000,'Asia/Shanghai',1,9999999999999,1,1,'report');
                 INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts,retry_at) VALUES
                   (app.current_wid(),'occ-pend','rt-on',1,9999999999999,'pending',1,'每日汇总','汇报今日要点','report','schedule',0,5,NULL),
                   (app.current_wid(),'occ-retry','rt-on',1,9999999999998,'retrying',1,'每日汇总','汇报今日要点','report','schedule',1,5,9999999999999);
                 INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
                   VALUES(app.current_wid(),'g-reset','项目群','{}',1,0,0,1,'b-reset',0);
                 INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES
                   (app.current_wid(),'g-reset','b-reset',1,1),
                   (app.current_wid(),'g-reset','b-peer',2,0);",
            )
            .await;

            let history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-reset")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-reset"))
                .await
                .unwrap();
            let preview = tx
                .preview_bot(links.as_ref(), &access, "reset_memory", "b-reset", history)
                .await
                .unwrap();
            assert!(!preview.blocked);
            let op = tx
                .execute_bot(links.as_ref(), &log, "reset-op-1", &preview.preview_id, None)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let fresh = op.replacement_id.expect("replacement bot created");

            // 1. Replacement inherited the enabled routine and pending unstarted occurrence.
            let (new_rt_id, new_enabled): (String, i64) = sqlx::query_as(
                "SELECT id, enabled FROM app.agent_routines WHERE wid=$1 AND bot_id=$2",
            )
            .bind(db.wid)
            .bind(&fresh)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(new_enabled, 1);

            let (pend_rt, pend_status): (String, String) = sqlx::query_as(
                "SELECT routine_id, status FROM app.routine_occurrences WHERE wid=$1 AND id='occ-pend'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(pend_rt, new_rt_id);
            assert_eq!(pend_status, "pending");

            // 2. Old bot's routine is disabled and non-pending occurrence cancelled.
            let (old_enabled, retry_status): (i64, String) = sqlx::query_as(
                "SELECT
                    (SELECT enabled FROM app.agent_routines WHERE wid=$1 AND id='rt-on'),
                    (SELECT status FROM app.routine_occurrences WHERE wid=$1 AND id='occ-retry')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(old_enabled, 0);
            assert_eq!(retry_status, "cancelled");

            // 3. Replacement inherited group membership and lead role.
            let (lead, fresh_member, old_member): (Option<String>, bool, bool) = sqlx::query_as(
                "SELECT
                    (SELECT lead_bot_id FROM app.native_groups WHERE wid=$1 AND id='g-reset'),
                    EXISTS(SELECT FROM app.group_members WHERE wid=$1 AND group_id='g-reset' AND bot_id=$2 AND manager=1),
                    EXISTS(SELECT FROM app.group_members WHERE wid=$1 AND group_id='g-reset' AND bot_id='b-reset')",
            )
            .bind(db.wid)
            .bind(&fresh)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(lead.as_deref(), Some(fresh.as_str()));
            assert!(fresh_member);
            assert!(!old_member);
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    #[tokio::test]
    async fn d07_session_event_tuple_cursor_and_domain_cleaner_verify_coverage() {
        use core_domain::domains::bots::{Cleaner as _, CleanupOwner};
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let h64 = "a".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                       (app.current_wid(),'b-p4','personal','local-owner','active','清理测试',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b-p4','local-owner',0,2);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c1','b-p4','local-owner','open','短会话'),
                       (app.current_wid(),'c10','b-p4','local-owner','open','更长会话');
                     -- 260 events in 'c1' span the 256-row page boundary, followed by 5 events in 'c10'.
                     -- Under string concatenation 'c10:...' < 'c1:...' skipped 'c10'; tuple cursor covers all.
                     INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                       SELECT app.current_wid(),'c1',g,'e'||lpad(g::text,3,'0'),1,'input','{{}}'::jsonb,g
                       FROM generate_series(1,260) g;
                     INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                       SELECT app.current_wid(),'c10',g,'e'||lpad(g::text,3,'0'),1,'input','{{}}'::jsonb,g
                       FROM generate_series(1,5) g;
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
                       VALUES(app.current_wid(),'m-p4','b-p4','local-owner',1,'assistant','message','k-p4','正文',1);
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs-p4','personal','local-owner','c1','b-p4','k','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                       VALUES(app.current_wid(),'t-p4','b-p4','local-owner','c1','succeeded',1,100,2);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                       VALUES(app.current_wid(),'run-p4','t-p4','personal','local-owner','c1','b-p4','rs-p4',1,'w','m',1,'m','ended',1,2);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at) VALUES
                       (app.current_wid(),'tc-p4','t-p4','run-p4','personal','local-owner','c1','b-p4','rs-p4','e1','p1','skill.delete','1','connector','s1','{{}}','{{}}','{h64}','awaiting_approval',1),
                       (app.current_wid(),'dc-p4','t-p4','run-p4','personal','local-owner','c1','b-p4','rs-p4','e2','p2','device.exec','1','device','dev-p4','{{}}','{{}}','{h64}','cancelled',1);
                     -- D04 residuals (grant already revoked, queued device_call does not hold lease so lease must be released)
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
                       VALUES(app.current_wid(),'dev-p4','personal','local-owner','Mac','macos','1','bound','[]',1,1);
                     INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
                       VALUES(app.current_wid(),'dev-p4','shared','personal','local-owner',1,'{{}}','active',1);
                     INSERT INTO app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,local_policy_version,scope_json,status,created_at,expires_at,version)
                       VALUES(app.current_wid(),'dg-p4','personal','local-owner','b-p4','dev-p4','shared',1,'{{}}','revoked',1,100,1);
                     INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,result_hash,result_json,received_at,created_at,version,result_in_tool)
                       VALUES(app.current_wid(),'dc-p4','personal','local-owner','b-p4','device','dev-p4','dg-p4','shared',1,1,'queued',0,0,100,NULL,'null',NULL,1,1,false);
                     INSERT INTO app.device_resource_leases(wid,device_id,resource,task_id,acquired_at)
                       VALUES(app.current_wid(),'dev-p4','screen','t-p4',1);
                     -- D09 residual (pending approval with no rules/settings)
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
                       VALUES(app.current_wid(),'apr-p4','tc-p4','personal','local-owner','{h64}',1,'pending',1,9999999999999);
                     -- D11 residuals (already disabled/deleted routine with unredacted name/prompt + running occurrence)
                     INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind,deleted_at)
                       VALUES(app.current_wid(),'rt-p4','b-p4','私密名称','私密指令','interval',3600000,'Asia/Shanghai',0,1,1,1,'report',1);
                     INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
                       VALUES(app.current_wid(),'occ-p4','rt-p4',1,1,'running','t-p4',1,'私密名称','私密指令','report','schedule',1,5);
                     -- D13 residuals (lead_bot_id + group_conversations with no group_members)
                     INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
                       VALUES(app.current_wid(),'g-p4','群','{{}}',1,0,0,1,'b-p4',0);
                     INSERT INTO app.group_conversations(wid,group_id,bot_id,conversation_id,through_seq)
                       VALUES(app.current_wid(),'g-p4','b-p4','c1',1);
                     -- D16 residual (pending vault_requests with no vault_wakeups)
                     INSERT INTO app.vault_requests(wid,id,kind,requester,conversation_id,message_id,status,created_at,expires_at)
                       VALUES(app.current_wid(),'vr-p4','fill','bot:b-p4','c1','m-p4','pending',1,9999999999999);
                     -- D17 residual (disabled monitor)
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                       VALUES(app.current_wid(),'conn-p4','gh','','http','github',1);
                     INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,enabled,created_at)
                       VALUES(app.current_wid(),'mon-p4','conn-p4','b-p4','仓库监控',0,1);
                     -- D21 residuals (already deleted alias, but stock_history_messages & compactions remain)
                     INSERT INTO app.stock_history_aliases(wid,scope_id,session_id,bot_id,deleted_at)
                       VALUES(app.current_wid(),'sc1','s1','b-p4',1);
                     INSERT INTO app.stock_history_messages(wid,scope_id,external_id,session_id,message_id,source_hash,source_cursor)
                       VALUES(app.current_wid(),'sc1','ext1','s1','m-p4','{h64}',1);
                     INSERT INTO app.stock_history_compactions(wid,conversation_id,entry_id,summary,covered_count,source_hash,created_at)
                       VALUES(app.current_wid(),'c1','ent1','摘要',1,'{h64}',1);
                     UPDATE app.bots SET status='deleted' WHERE wid=app.current_wid() AND id='b-p4';
                     INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase,page_cursor)
                       VALUES(app.current_wid(),'op-p4','pv-p4','b-p4',1,'references','');"
                ),
            )
            .await;

            // 1. DomainCleaner::verify rejects residuals on D07/D04/D09/D11/D13/D16/D17/D21 before clean_bot.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            for owner in [
                CleanupOwner::D07,
                CleanupOwner::D04,
                CleanupOwner::D09,
                CleanupOwner::D11,
                CleanupOwner::D13,
                CleanupOwner::D16,
                CleanupOwner::D17,
                CleanupOwner::D21,
            ] {
                assert!(
                    !DomainCleaner(owner)
                        .verify(&mut tx, "op-p4", "b-p4")
                        .await
                        .unwrap(),
                    "{owner:?} verify must detect residual rows before clean_bot"
                );
            }
            drop(tx);

            // 2. Drive the full clean_bot state machine; D07 paginates across 'c1' and 'c10' in >=2 pages
            //    using the tuple cursor, and every cleaner's verify passes before finish_bot completes.
            let cleaners = cleaners(links.clone()).unwrap();
            let mut d07_pages = 0usize;
            for _ in 0..60 {
                let current_phase: String = sqlx::query_scalar(
                    "SELECT phase FROM app.bot_lifecycle_operations WHERE wid=$1 AND id='op-p4'",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                if current_phase == "messages" {
                    d07_pages += 1;
                }
                tx.clean_bot(&cleaners, &work).await.unwrap();
                tx.commit().await.unwrap();
            }
            assert!(d07_pages >= 2, "D07 tuple cursor must paginate >=2 pages");
            let unredacted: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.session_event WHERE wid=$1 AND kind<>'redaction'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(unredacted, 0);
            let done = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("op-p4", links.as_ref())
                .await
                .unwrap();
            assert_eq!(done.status, "completed");
        })
        .await;
    }

    #[tokio::test]
    async fn d08_d07_d20_verify_catches_plaintext_runtime_and_wecom_origin_residuals() {
        use core_domain::domains::bots::{Cleaner as _, CleanupOwner};
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let h64 = "c".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                       (app.current_wid(),'b-v','personal','local-owner','active','核验助手',1),
                       (app.current_wid(),'b-other','personal','local-owner','active','协作助手',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq)
                       VALUES(app.current_wid(),'b-v','local-owner',0,1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-v','b-v','local-owner','open','私密对话'),
                       (app.current_wid(),'c-child','b-other','local-owner','open','子会话');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-v','b-v','local-owner','c-v','succeeded','私密目标',1,100,2),
                       (app.current_wid(),'t-child','b-other','local-owner','c-child','succeeded','子任务',1,100,2);
                     UPDATE app.inbox SET active_task_id='t-v' WHERE wid=app.current_wid() AND bot_id='b-v';
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs-v','personal','local-owner','c-v','b-v','k','1','1','active',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                       VALUES(app.current_wid(),'run-v','t-v','personal','local-owner','c-v','b-v','rs-v',1,'w','m',1,'m','active',1);
                     -- D08 residuals: tool_calls media + retention_stage<2, plaintext a2a_messages, active task_run
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,media,retention_stage,created_at)
                       VALUES(app.current_wid(),'tc-v','t-v','run-v','personal','local-owner','c-v','b-v','rs-v','e1','p1','web.fetch','1','connector','c','{{}}','{{}}','{h64}','succeeded','null','{h64}','[{{\"url\":\"x\"}}]',1,1);
                     INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,result,created_at)
                       VALUES(app.current_wid(),'a2a-v','tc-v','t-v','b-v','b-other','c-child','t-child','t-v',1,'succeeded','{{\"prompt\":\"私密委派\"}}','私密结果',1);
                     -- D07 residuals: note items, history, handover, incomplete deletion job, inbox.active_task_id
                     INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,task_id,created_at,updated_at)
                       VALUES(app.current_wid(),'c-v','ni-1',1,'b-v','fact','笔记正文','t-v',1,1);
                     INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,task_id,edited_by_task_id,created_at,archived_at)
                       VALUES(app.current_wid(),'nih-1','c-v','ni-1','b-v','fact','旧笔记','t-v','t-v',1,2);
                     INSERT INTO app.conversation_handovers(wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,notes_snapshot_json,gathered_at,created_at)
                       VALUES(app.current_wid(),'c-v','b-v','e1','e2',1,2,'交接正文','m','[]',2,2);
                     INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at)
                       VALUES(app.current_wid(),'mdj-1','b-v','[]',1);
                     -- D20 residual: detached task origin still carrying reply address (connector_id already NULL)
                     INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
                       VALUES(app.current_wid(),'t-v',NULL,'b-v',1,'chat-secret','single','user-secret');
                     -- Retire bot and enqueue lifecycle operation so clean_bot sets app.bot_cleanup_operation.
                     UPDATE app.bots SET status='deleted' WHERE wid=app.current_wid() AND id='b-v';
                     INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase,page_cursor)
                       VALUES(app.current_wid(),'op-v','pv-v','b-v',1,'references','');"
                ),
            )
            .await;

            // Verify catches D08, D07, and D20 residuals before clean_bot runs.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            for owner in [CleanupOwner::D08, CleanupOwner::D07, CleanupOwner::D20] {
                assert!(
                    !DomainCleaner(owner).verify(&mut tx, "op-v", "b-v").await.unwrap(),
                    "{owner:?} verify must catch residuals before clean_bot"
                );
            }
            drop(tx);

            // Drive cleanup through the formal clean_bot state machine (sets GUC, runs cleaners,
            // runs every cleaner's verify, and finishes via CLEANUP_REMAINS).
            let cleaners = cleaners(links.clone()).unwrap();
            for _ in 0..40 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                tx.clean_bot(&cleaners, &work).await.unwrap();
                tx.commit().await.unwrap();
            }
            let done = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("op-v", links.as_ref())
                .await
                .unwrap();
            assert_eq!(done.status, "completed");

            // Audit rows remain intact while private payloads/reply destinations are wiped.
            let (a2a_exists, mdj_done, origin_exists, origin_chat, origin_sender): (
                bool,
                bool,
                bool,
                Option<String>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT
                    EXISTS(SELECT FROM app.a2a_messages WHERE wid=$1 AND id='a2a-v' AND payload='{}' AND result IS NULL),
                    EXISTS(SELECT FROM app.message_deletion_jobs WHERE wid=$1 AND id='mdj-1' AND completed_at IS NOT NULL),
                    EXISTS(SELECT FROM app.personal_wecom_task_origins WHERE wid=$1 AND task_id='t-v'),
                    (SELECT chat_id FROM app.personal_wecom_task_origins WHERE wid=$1 AND task_id='t-v'),
                    (SELECT sender_userid FROM app.personal_wecom_task_origins WHERE wid=$1 AND task_id='t-v')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(a2a_exists);
            assert!(mdj_done);
            assert!(origin_exists);
            assert!(origin_chat.is_none());
            assert!(origin_sender.is_none());
        })
        .await;
    }

    struct DeviceVerifier(Uuid, String);
    impl GrantVerifier for DeviceVerifier {
        async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(request.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Device(self.1.clone()),
                std::collections::BTreeSet::new(),
                1,
                None,
            ))
        }
    }

    async fn device_ctx(wid: Uuid, device: &str) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "POST /dcp/v1/result".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "device-test".into(),
        })
        .unwrap();
        DeviceVerifier(wid, device.to_owned())
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                RouteId("/dcp/v1/result"),
                &call(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn delete_bot_preserves_device_calls_and_allows_late_receipt_and_review() {
        use core_domain::{
            domains::{
                devices::{Owner, ReceiptProof, ReceiptStatus, Resolution},
                vault::VaultKey,
            },
            legacy_digest::hash,
        };
        use core_store::domains::runtime::bridge::DeviceRecovery;

        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let (dir, log) = open_journal(&db);
            let h64 = "d".repeat(64);
            let owner = Owner {
                workspace: "personal".into(),
                user: "local-owner".into(),
                core: "core".into(),
                public_core: "core".into(),
                nex_user: None,
                host: None,
            };

            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.memberships(wid,workspace_id,user_id,status)
                   VALUES(app.current_wid(),'personal','local-owner','active');
                 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                   VALUES(app.current_wid(),'owner-sess','personal','local-owner','native-v1',9007199254740991,1);
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,version) VALUES
                   (app.current_wid(),'b-dev','personal','local-owner','active','设备助手',1),
                   (app.current_wid(),'b-stop','personal','local-owner','active','停任务助手',1),
                   (app.current_wid(),'b-keep','personal','local-owner','active','留存助手',1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                   (app.current_wid(),'b-dev','local-owner',0,1),
                   (app.current_wid(),'b-stop','local-owner',0,1),
                   (app.current_wid(),'b-keep','local-owner',0,1);",
            )
            .await;

            // Pair 4 devices:
            // - dev_late: running call that receives a late receipt after bot delete
            // - dev_rev:  unknown call closed via owner review after bot delete
            // - dev_q:    queued call whose screen lease must be released on bot delete
            // - dev_stop: running call on b-stop whose task is stopped via retire_bot_links/stop_bot_work
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let pair_late = tx
                .pair_device(&owner, "MacLate", None, "macos", Some("m-late"), &[])
                .await
                .unwrap();
            let link_late = tx.device_token(&pair_late.token).await.unwrap();
            tx.attach_device(&link_late).await.unwrap();

            let pair_rev = tx
                .pair_device(&owner, "MacRev", None, "macos", Some("m-rev"), &[])
                .await
                .unwrap();
            let link_rev = tx.device_token(&pair_rev.token).await.unwrap();
            tx.attach_device(&link_rev).await.unwrap();

            let pair_q = tx
                .pair_device(&owner, "MacQueued", None, "macos", Some("m-q"), &[])
                .await
                .unwrap();

            let pair_stop = tx
                .pair_device(&owner, "MacStop", None, "macos", Some("m-stop"), &[])
                .await
                .unwrap();
            let link_stop = tx.device_token(&pair_stop.token).await.unwrap();
            tx.attach_device(&link_stop).await.unwrap();
            tx.commit().await.unwrap();

            let dev_late = &pair_late.device_id;
            let dev_rev = &pair_rev.device_id;
            let dev_q = &pair_q.device_id;
            let dev_stop = &pair_stop.device_id;
            let cut_id = fence.cut_id();
            let cut_epoch = fence.cut_epoch() as i64;
            let owner_epoch = fence.epoch() as i64;

            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-dev','b-dev','local-owner','open','设备会话'),
                       (app.current_wid(),'c-stop','b-stop','local-owner','open','停任务会话');
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                       (app.current_wid(),'rs-dev','personal','local-owner','c-dev','b-dev','k-dev','1','1','active',1),
                       (app.current_wid(),'rs-stop','personal','local-owner','c-stop','b-stop','k-stop','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-late','b-dev','local-owner','c-dev','running','执行命令',1,9007199254740991,NULL),
                       (app.current_wid(),'t-rev','b-dev','local-owner','c-dev','cancelled','待核对命令',1,9007199254740991,2),
                       (app.current_wid(),'t-q','b-dev','local-owner','c-dev','cancelled','排队命令',1,9007199254740991,2),
                       (app.current_wid(),'t-stop','b-stop','local-owner','c-stop','running','停任务命令',1,9007199254740991,NULL);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                       (app.current_wid(),'run-late','t-late','personal','local-owner','c-dev','b-dev','rs-dev',1,'w','m',1,'m','active',1,NULL),
                       (app.current_wid(),'run-rev','t-rev','personal','local-owner','c-dev','b-dev','rs-dev',1,'w','m',1,'m','ended',1,2),
                       (app.current_wid(),'run-q','t-q','personal','local-owner','c-dev','b-dev','rs-dev',1,'w','m',1,'m','ended',1,2),
                       (app.current_wid(),'run-stop','t-stop','personal','local-owner','c-stop','b-stop','rs-stop',1,'w','m',1,'m','active',1,NULL);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at) VALUES
                       (app.current_wid(),'dc-late','t-late','run-late','personal','local-owner','c-dev','b-dev','rs-dev','e1','p1','device.exec','1','device','{dev_late}','{{}}','{{}}','{h64}','executing',1),
                       (app.current_wid(),'dc-rev','t-rev','run-rev','personal','local-owner','c-dev','b-dev','rs-dev','e2','p2','device.exec','1','device','{dev_rev}','{{}}','{{}}','{h64}','unknown',1),
                       (app.current_wid(),'dc-q','t-q','run-q','personal','local-owner','c-dev','b-dev','rs-dev','e3','p3','device.exec','1','device','{dev_q}','{{}}','{{}}','{h64}','cancelled',1),
                       (app.current_wid(),'dc-stop','t-stop','run-stop','personal','local-owner','c-stop','b-stop','rs-stop','e4','p4','device.exec','1','device','{dev_stop}','{{}}','{{}}','{h64}','executing',1);
                     INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at) VALUES
                       (app.current_wid(),'{dev_late}','shared','personal','local-owner',1,'{{}}','active',1),
                       (app.current_wid(),'{dev_rev}','shared','personal','local-owner',1,'{{}}','active',1),
                       (app.current_wid(),'{dev_q}','shared','personal','local-owner',1,'{{}}','active',1),
                       (app.current_wid(),'{dev_stop}','shared','personal','local-owner',1,'{{}}','active',1);
                     INSERT INTO app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,local_policy_version,scope_json,status,created_at,expires_at,version) VALUES
                       (app.current_wid(),'dg-late','personal','local-owner','b-dev','{dev_late}','shared',1,'{{}}','active',1,9007199254740991,1),
                       (app.current_wid(),'dg-rev','personal','local-owner','b-dev','{dev_rev}','shared',1,'{{}}','active',1,9007199254740991,1),
                       (app.current_wid(),'dg-q','personal','local-owner','b-dev','{dev_q}','shared',1,'{{}}','active',1,9007199254740991,1),
                       (app.current_wid(),'dg-stop','personal','local-owner','b-stop','{dev_stop}','shared',1,'{{}}','active',1,9007199254740991,1);
                     INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,lease_issued_at,lease_expires_at,deadline_at,result_hash,result_json,received_at,created_at,version,result_in_tool) VALUES
                       (app.current_wid(),'dc-late','personal','local-owner','b-dev','device','{dev_late}','dg-late','shared',1,1,'running',1,1,1,20000,9007199254740991,NULL,'null',NULL,1,1,false),
                       (app.current_wid(),'dc-rev','personal','local-owner','b-dev','device','{dev_rev}','dg-rev','shared',1,1,'unknown',1,1,NULL,NULL,9007199254740991,NULL,'null',NULL,1,1,false),
                       (app.current_wid(),'dc-q','personal','local-owner','b-dev','device','{dev_q}','dg-q','shared',1,1,'queued',0,0,NULL,NULL,9007199254740991,NULL,'null',NULL,1,1,false),
                       (app.current_wid(),'dc-stop','personal','local-owner','b-stop','device','{dev_stop}','dg-stop','shared',1,1,'running',1,1,1,20000,9007199254740991,NULL,'null',NULL,1,1,false);
                     INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,operation,argument_hash,read_only) VALUES
                       (app.current_wid(),'dc-late','{dev_late}','{}','{}','{cut_id}',{cut_epoch},{owner_epoch},'t-late','c-dev','device.exec',NULL,'{h64}',false),
                       (app.current_wid(),'dc-rev','{dev_rev}','{}','{}','{cut_id}',{cut_epoch},{owner_epoch},'t-rev','c-dev','device.exec',NULL,'{h64}',false),
                       (app.current_wid(),'dc-stop','{dev_stop}','{}','{}','{cut_id}',{cut_epoch},{owner_epoch},'t-stop','c-stop','device.exec',NULL,'{h64}',false);
                     INSERT INTO app.device_resource_leases(wid,device_id,resource,task_id,acquired_at) VALUES
                       (app.current_wid(),'{dev_late}','screen','t-late',1),
                       (app.current_wid(),'{dev_rev}','screen','t-rev',1),
                       (app.current_wid(),'{dev_q}','screen','t-q',1),
                       (app.current_wid(),'{dev_stop}','screen','t-stop',1);",
                    link_late.credential,
                    link_late.socket,
                    link_rev.credential,
                    link_rev.socket,
                    link_stop.credential,
                    link_stop.socket,
                ),
            )
            .await;

            // 1. Stopping an open task via stop_bot_work (retire_bot_links) marks its tool_call
            //    unknown while preserving device_calls.status='running' and its screen lease.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.retire_bot_links("b-stop", "op-stop", None).await.unwrap();
            tx.commit().await.unwrap();
            let (stop_tc, stop_dc, stop_lease): (String, String, bool) = sqlx::query_as(
                "SELECT
                    (SELECT status FROM app.tool_calls WHERE wid=$1 AND id='dc-stop'),
                    (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-stop'),
                    EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen')",
            )
            .bind(db.wid)
            .bind(dev_stop)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(stop_tc, "unknown");
            assert_eq!(stop_dc, "running");
            assert!(stop_lease, "screen lease must stay held while device_call is running");

            // 2. While t-late is open, preview_bot blocks only via the existing open-task blocker.
            let history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-dev")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-dev"))
                .await
                .unwrap();
            let blocked_preview = tx
                .preview_bot(links.as_ref(), &access, "delete", "b-dev", history)
                .await
                .unwrap();
            assert!(blocked_preview.blocked);
            drop(tx);

            // 3. Once t-late is stopped (tool_call transitions to unknown; device_call stays running),
            //    preview_bot is unblocked and full bot deletion completes without mutating device_calls.status.
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.tasks SET status='cancelled', ended_at=2 WHERE wid=app.current_wid() AND id='t-late';
                 UPDATE app.task_runs SET status='interrupted', ended_at=2 WHERE wid=app.current_wid() AND id='run-late';
                 UPDATE app.tool_calls SET status='unknown', version=version+1 WHERE wid=app.current_wid() AND id='dc-late';",
            )
            .await;
            let history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-dev")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-dev"))
                .await
                .unwrap();
            let preview = tx
                .preview_bot(links.as_ref(), &access, "delete", "b-dev", history)
                .await
                .unwrap();
            assert!(!preview.blocked, "stopped task with running/unknown device_calls must not block delete");
            let op = tx
                .execute_bot(links.as_ref(), &log, "del-dev-op", &preview.preview_id, None)
                .await
                .unwrap();
            assert_eq!(op.status, "cleaning");
            tx.commit().await.unwrap();

            let cleaners = cleaners(links.clone()).unwrap();
            for _ in 0..40 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                tx.clean_bot(&cleaners, &work).await.unwrap();
                tx.commit().await.unwrap();
            }
            let done = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("del-dev-op", links.as_ref())
                .await
                .unwrap();
            assert_eq!(done.status, "completed");

            let (dc_late_st, dc_rev_st, dc_q_st, lease_late, lease_rev, lease_q, active_grants): (
                String,
                String,
                String,
                bool,
                bool,
                bool,
                i64,
            ) = sqlx::query_as(
                "SELECT
                    (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-late'),
                    (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-rev'),
                    (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-q'),
                    EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen'),
                    EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$3 AND resource='screen'),
                    EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$4 AND resource='screen'),
                    (SELECT count(*) FROM app.device_grants WHERE wid=$1 AND bot_id='b-dev' AND status='active')",
            )
            .bind(db.wid)
            .bind(dev_late)
            .bind(dev_rev)
            .bind(dev_q)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(dc_late_st, "running");
            assert_eq!(dc_rev_st, "unknown");
            assert_eq!(dc_q_st, "queued");
            assert!(lease_late, "running device_call must retain its screen lease");
            assert!(lease_rev, "unknown device_call must retain its screen lease");
            assert!(!lease_q, "queued device_call must release its screen lease");
            assert_eq!(active_grants, 0);

            // 4. Late receipt for dc-late still settles cleanly after bot deletion, and sweep releases its lease.
            let vault_key = VaultKey::from_root(&[9; 32], None).unwrap();
            let dctx = device_ctx(db.wid, dev_late).await;
            let wire_hash = hash("{\"ok\":true}");
            let proof = ReceiptProof {
                id: "dc-late",
                device: dev_late,
                digest: &h64,
                wire_hash: &wire_hash,
                failed: false,
            };
            let prepared = store
                .read(&ctx)
                .await
                .unwrap()
                .device_call_masks(&vault_key, &proof, None)
                .await
                .unwrap()
                .prepare(&json!({"ok": true}))
                .unwrap();
            let mut tx = store.write(&dctx, &fence).await.unwrap();
            assert_eq!(
                tx.accept_device_result(&link_late, &proof, &prepared, &DeviceRecovery)
                    .await
                    .unwrap(),
                ReceiptStatus::Settled
            );
            tx.commit().await.unwrap();

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.sweep_devices(false, &DeviceRecovery).await.unwrap();
            tx.commit().await.unwrap();
            let (dc_late_after, lease_late_after, lease_rev_still): (String, bool, bool) =
                sqlx::query_as(
                    "SELECT
                        (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-late'),
                        EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen'),
                        EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$3 AND resource='screen')",
                )
                .bind(db.wid)
                .bind(dev_late)
                .bind(dev_rev)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(dc_late_after, "succeeded");
            assert!(!lease_late_after, "late receipt must allow screen lease cleanup");
            assert!(lease_rev_still, "unresolved unknown call must keep its screen lease");

            // 5. Pending owner review for dc-rev still closes cleanly after bot deletion and releases its lease.
            let reviews = store
                .read(&ctx)
                .await
                .unwrap()
                .pending_device_reviews(&owner)
                .await
                .unwrap();
            let rev = reviews
                .iter()
                .find(|r| r.call == "dc-rev")
                .expect("dc-rev pending review must exist");
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.resolve_device_review(
                &owner,
                rev,
                Resolution::ClosedUnknown,
                "已人工核对设备状态",
                &DeviceRecovery,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let (dc_rev_after, rev_decision, lease_rev_after): (String, Option<String>, bool) =
                sqlx::query_as(
                    "SELECT
                        (SELECT status FROM app.device_calls WHERE wid=$1 AND id='dc-rev'),
                        (SELECT decision FROM app.device_receipt_reviews WHERE wid=$1 AND call_id='dc-rev'),
                        EXISTS(SELECT FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen')",
                )
                .bind(db.wid)
                .bind(dev_rev)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(dc_rev_after, "cancelled");
            assert_eq!(rev_decision.as_deref(), Some("closed_unknown"));
            assert!(!lease_rev_after, "closing pending review must release screen lease");

            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    #[tokio::test]
    async fn d27_lifecycle_preview_delete_reset_memory_pagination_and_route_wiring() {
        use axum::http::Method;
        use core_domain::domains::bots::Cleaner as _;

        // 1. Lifecycle HTTP routes and background sweep jobs are enabled in compose.
        let absent = super::super::unavailable();
        for path in [
            "/api/bots/lifecycle/preview",
            "/api/bots/lifecycle/execute",
            "/api/bots/lifecycle/recheck",
        ] {
            assert!(
                !absent.contains_key(&(Method::POST, path)),
                "{path} must not be disabled in unavailable()"
            );
        }
        for registry in [
            super::super::JOBS,
            super::super::APPLE_JOBS,
            super::super::FINANCE_JOBS,
            super::super::BOTH_JOBS,
        ] {
            for name in [
                "bots.lifecycle",
                "attachments.objects",
                "attachments.archive",
            ] {
                assert_eq!(
                    registry
                        .iter()
                        .flat_map(|jobs| jobs.iter())
                        .filter(|job| job.name == name)
                        .count(),
                    1,
                    "{name}"
                );
            }
        }

        isolated(|db| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let links = build_links(&db, &store).await;
            let (dir, log) = open_journal(&db);
            let h64 = "a".repeat(64);
            let b64 = "b".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                       VALUES(app.current_wid(),'owner-sess','personal','local-owner','local',9007199254740991,1);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,instructions,version) VALUES
                       (app.current_wid(),'b-del','personal','local-owner','active','待删记忆助手','指令1',1),
                       (app.current_wid(),'b-reset','personal','local-owner','active','重置记忆助手','指令2',1),
                       (app.current_wid(),'b-keep','personal','local-owner','active','留存助手','指令3',1),
                       (app.current_wid(),'b-ext','personal','local-owner','active','外部助手','',1);
                     INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
                       VALUES(app.current_wid(),'b-ext','grok',repeat('e',64),1,1);
                     INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version) VALUES
                       (app.current_wid(),'b-del','personal','local-owner','{{}}','ask',1),
                       (app.current_wid(),'b-reset','personal','local-owner','{{}}','ask',1),
                       (app.current_wid(),'b-keep','personal','local-owner','{{}}','ask',1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id,read_seq,next_seq) VALUES
                       (app.current_wid(),'b-del','local-owner',0,3),
                       (app.current_wid(),'b-reset','local-owner',0,2),
                       (app.current_wid(),'b-keep','local-owner',0,3),
                       (app.current_wid(),'b-ext','local-owner',0,1);
                     INSERT INTO app.workspace_memory_settings(wid,id,enabled,organizer_bot_id)
                       VALUES(app.current_wid(),1,1,'b-ext');
                     INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,model,daily_budget,cursor_seq,updated_at) VALUES
                       (app.current_wid(),'b-del',1,'m-del',50000,42,1),
                       (app.current_wid(),'b-reset',1,'m-reset',80000,99,1),
                       (app.current_wid(),'b-keep',1,'m-keep',60000,10,1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'c-del','b-del','local-owner','open','待删对话'),
                       (app.current_wid(),'c-reset','b-reset','local-owner','open','重置对话'),
                       (app.current_wid(),'c-keep','b-keep','local-owner','open','留存对话');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
                       (app.current_wid(),'t-del','b-del','local-owner','c-del','succeeded',1,100,2),
                       (app.current_wid(),'t-reset','b-reset','local-owner','c-reset','succeeded',1,100,2);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms,conversation_id) VALUES
                       (app.current_wid(),'m-del-1','b-del','local-owner',1,'user','message','k-del-1','待删原话','t-del',1,'c-del'),
                       (app.current_wid(),'m-keep-1','b-keep','local-owner',1,'user','message','k-keep-1','留存原话',NULL,1,'c-keep');
                     -- Books + documents (bot-private with write receipt, standalone workspace doc, workspace book doc, and other bot doc).
                     INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,status,version,created_at,updated_at) VALUES
                       (app.current_wid(),'kb-del-priv','personal','local-owner','del-priv','私有书','desc','bot','b-del','active',1,1,1),
                       (app.current_wid(),'kb-del-ws','personal','local-owner','del-ws','共享书','desc','workspace','b-del','active',1,1,1);
                     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id,access_level) VALUES
                       (app.current_wid(),'doc-del-priv','personal','local-owner','bot','b-del','私有文档','memory/doc-del-priv','{h64}','{{}}','active',1,1,'kb-del-priv','L3'),
                       (app.current_wid(),'doc-del-ws','personal','local-owner','workspace','b-del','共享独立文档','memory/doc-del-ws','{h64}','{{}}','active',1,1,NULL,'L1'),
                       (app.current_wid(),'doc-del-ws-book','personal','local-owner','workspace','b-del','共享书内文档','memory/doc-del-ws-book','{h64}','{{}}','active',1,1,'kb-del-ws','L1'),
                       (app.current_wid(),'doc-reset-priv','personal','local-owner','bot','b-reset','重置前私有文档','memory/doc-reset-priv','{h64}','{{}}','active',1,1,NULL,'L3'),
                       (app.current_wid(),'doc-keep-priv','personal','local-owner','bot','b-keep','他人私有文档','memory/doc-keep-priv','{h64}','{{}}','active',1,1,NULL,'L3');
                     INSERT INTO app.memory_content(wid,document_id,content) VALUES
                       (app.current_wid(),'doc-del-priv','私密正文 /api/attachments/a-del-priv'),
                       (app.current_wid(),'doc-del-ws','共享正文 /api/attachments/a-del-ws'),
                       (app.current_wid(),'doc-del-ws-book','共享书内正文'),
                       (app.current_wid(),'doc-reset-priv','重置前正文'),
                       (app.current_wid(),'doc-keep-priv','他人正文');
                     INSERT INTO app.memory_document_versions(wid,document_id,version,content,title,content_hash) VALUES
                       (app.current_wid(),'doc-del-priv',1,'私密正文','私有文档','{h64}');
                     INSERT INTO app.memory_write_receipts(wid,tool_call_id,workspace_id,owner_user_id,bot_id,memory_document_id,expected_version,committed_version,content_hash,storage_key,result_hash,committed_at)
                       VALUES(app.current_wid(),'rcpt-del','personal','local-owner','b-del','doc-del-priv',0,1,'{h64}','memory/doc-del-priv','{b64}',1);
                     INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at) VALUES
                       (app.current_wid(),'document','doc-del-priv','test',1,decode('00000000','hex'),'{h64}',1);
                     -- Workspace memories (bot-private + shared workspace note).
                     INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,bot_id,kind,title,content,tags_json,source_kind,source_ref,sensitivity,status,version,content_hash,created_at,updated_at) VALUES
                       (app.current_wid(),'note-del-priv','personal','local-owner','bot','b-del','fact','私有笔记','私密内容','[\"p\"]','agent','doc:doc-del-priv','restricted','active',1,'{h64}',1,1),
                       (app.current_wid(),'note-del-ws','personal','local-owner','workspace','b-del','fact','共享笔记','共享内容','[]','ui','','normal','active',1,'{h64}',1,1);
                     INSERT INTO app.workspace_memory_versions(wid,memory_id,version,title,content,tags_json,content_hash,actor,created_at) VALUES
                       (app.current_wid(),'note-del-priv',1,'私有笔记','私密内容','[\"p\"]','{h64}','bot:b-del',1);
                     -- 70 bot-private automatic memories for b-del (forces >=2 pages in Phase::Memories),
                     -- plus 1 private memory for b-keep, plus surviving user-owned topics for b-del and b-reset.
                     INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                       SELECT app.current_wid(),'mem-del-'||lpad(g::text,3,'0'),'b-del','fact','私有事实'||g,'内容'||g,'[{{\"id\":\"m-del-1\",\"hash\":\"{h64}\"}}]',1,1
                       FROM generate_series(1,70) g;
                     INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at) VALUES
                       (app.current_wid(),'mem-keep-1','b-keep','fact','留存事实','留存内容','[{{\"id\":\"m-keep-1\",\"hash\":\"{h64}\"}}]',1,1),
                       (app.current_wid(),'topic-user-del','b-del','topic','用户共享主题','摘要','[{{\"id\":\"m-del-1\",\"hash\":\"{h64}\"}},{{\"id\":\"m-keep-1\",\"hash\":\"{b64}\"}}]',1,1),
                       (app.current_wid(),'topic-user-reset','b-reset','topic','重置保留主题','摘要','[{{\"id\":\"m-keep-1\",\"hash\":\"{b64}\"}}]',1,1);
                     INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at) VALUES
                       (app.current_wid(),'topic-user-del',1,'历史摘要','[{{\"id\":\"m-del-1\",\"hash\":\"{h64}\"}},{{\"id\":\"m-keep-1\",\"hash\":\"{b64}\"}}]',1);
                     INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,maintainer) VALUES
                       (app.current_wid(),'topic-user-del','b-del','用户共享摘要','user','b-del'),
                       (app.current_wid(),'topic-user-reset','b-reset','重置保留摘要','user','b-reset');
                     INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at) VALUES
                       (app.current_wid(),'topic-user-del','b-del','steward','b-del','t-del','旧引文',1),
                       (app.current_wid(),'topic-user-del','b-keep','reader','b-del','t-del','旧引文2',1),
                       (app.current_wid(),'topic-user-reset','b-reset','steward','b-reset','t-reset','重置引文',1);
                     -- Episodes, core memory, background work/queues, and attachments.
                     INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json) VALUES
                       (app.current_wid(),'ep-del-1','b-del','c-del','e1','e2',1,2,'片段','总结','[]','[]',10,1,'简报','{{}}');
                     INSERT INTO app.assistant_core_memory(wid,scope,bot_id,content,version,updated_at) VALUES
                       (app.current_wid(),'bot','b-del','{{\"topics\":[{{\"ref\":\"memory:doc-del-priv\"}}]}}',1,1),
                       (app.current_wid(),'workspace','','{{\"about\":[\"用户偏好\"],\"topics\":[{{\"ref\":\"memory:doc-del-priv\"}},{{\"ref\":\"memory:doc-keep-priv\"}}]}}',1,1);
                     INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,last_seq,created_at) VALUES
                       (app.current_wid(),'mw-del','b-del','retain',ARRAY['m-del-1'],'{h64}',1,1,1);
                     INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status) VALUES
                       (app.current_wid(),'req-del',1,'b-del',0,0,'queued');
                     INSERT INTO app.memory_episode_requests(wid,conversation_id,through_seq,scan_seq,created_at) VALUES
                       (app.current_wid(),'c-del',5,0,1);
                     INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                       (app.current_wid(),'a-del-priv','b-del','memory:doc-del-priv','priv.txt','text/plain',4,1,NULL),
                       (app.current_wid(),'a-del-ws','b-del','memory:doc-del-ws','ws.txt','text/plain',4,1,NULL);"
                ),
            )
            .await;

            // 2. External bot reset_memory is rejected on preview (authorization boundary).
            let ext_history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-ext")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let ext_access = links
                .authorize(&mut tx, Action::Preview, Some("b-ext"))
                .await
                .unwrap();
            assert!(
                tx.preview_bot(links.as_ref(), &ext_access, "reset_memory", "b-ext", ext_history)
                    .await
                    .is_err(),
                "external bot reset_memory must be rejected"
            );
            drop(tx);

            // 3. Impact preview counts D27 bot-private records (1 doc + 70 memories + 1 note = 72;
            //    excludes workspace docs, shared notes, user topics, and other bots).
            let del_history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-del")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-del"))
                .await
                .unwrap();
            let stale_preview = tx
                .preview_bot(links.as_ref(), &access, "delete", "b-del", del_history)
                .await
                .unwrap();
            assert!(!stale_preview.blocked);
            assert_eq!(stale_preview.counts.memories, 72);
            tx.commit().await.unwrap();

            // Mutating D27 memory between preview and execute invalidates the preview ticket (409).
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                     VALUES(app.current_wid(),'mem-del-071','b-del','fact','新增事实','新内容','[{{\"id\":\"m-del-1\",\"hash\":\"{h64}\"}}]',2,2);"
                ),
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(matches!(
                tx.execute_bot(links.as_ref(), &log, "del-stale", &stale_preview.preview_id, None)
                    .await,
                Err(CoreError::Legacy { status: 409, .. })
            ));
            drop(tx);

            // 4. Fresh preview + execute delete + idempotent replay + conflicting preview rejection.
            let del_history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-del")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-del"))
                .await
                .unwrap();
            let preview = tx
                .preview_bot(links.as_ref(), &access, "delete", "b-del", del_history)
                .await
                .unwrap();
            assert_eq!(preview.counts.memories, 73);
            let op = tx
                .execute_bot(links.as_ref(), &log, "del-d27-op", &preview.preview_id, None)
                .await
                .unwrap();
            assert_eq!(op.status, "cleaning");
            assert!(op.replacement_id.is_none());
            // Idempotent replay with same requestId + previewId succeeds; mismatched previewId returns 409.
            let replay = tx
                .execute_bot(links.as_ref(), &log, "del-d27-op", &preview.preview_id, None)
                .await
                .unwrap();
            assert_eq!(replay.operation_id, "del-d27-op");
            assert!(matches!(
                tx.execute_bot(links.as_ref(), &log, "del-d27-op", "other-preview", None)
                    .await,
                Err(CoreError::Legacy { status: 409, .. })
            ));
            tx.commit().await.unwrap();

            // Background D27 work was already stopped during retire_bot_links before clean_bot runs.
            let (work_left, req_left, result_status): (i64, i64, String) = sqlx::query_as(
                "SELECT
                    (SELECT count(*) FROM app.memory_work WHERE wid=$1 AND bot_id='b-del'),
                    (SELECT count(*) FROM app.memory_episode_requests WHERE wid=$1 AND conversation_id='c-del'),
                    (SELECT status FROM app.memory_model_results WHERE wid=$1 AND request='req-del')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(work_left, 0);
            assert_eq!(req_left, 0);
            assert_eq!(result_status, "dropped");

            // MemoryCleanup::verify rejects residuals before cleanup runs.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(
                !MemoryCleanup
                    .verify(&mut tx, "del-d27-op", "b-del")
                    .await
                    .unwrap()
            );
            drop(tx);

            // Drive full production clean_bot state machine; Phase::Memories must paginate >= 2 pages.
            let prod = cleaners(links.clone()).unwrap();
            let mut d27_mem_pages = 0usize;
            for _ in 0..80 {
                let phase_step: (String, i16) = sqlx::query_as(
                    "SELECT phase, cleanup_step FROM app.bot_lifecycle_operations WHERE wid=$1 AND id='del-d27-op'",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                if phase_step == ("memories".into(), 0) {
                    d27_mem_pages += 1;
                }
                tx.clean_bot(&prod, &work).await.unwrap();
                tx.commit().await.unwrap();
            }
            assert!(d27_mem_pages >= 2, "D27 must paginate >=2 pages for 71 memories");
            let done = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("del-d27-op", links.as_ref())
                .await
                .unwrap();
            assert_eq!(done.status, "completed");

            // Verify every D27 delete invariant:
            // - Private doc redacted with receipt intact & zero content/versions/postings/vectors.
            // - Workspace docs (both standalone and in workspace book) active with bot_id=NULL.
            // - Bot-private memories/notes/episodes/core_memory cleared; workspace core_memory & other bot preserved.
            // - User topic preserved, b-del ref stripped while b-keep ref kept, b-keep elected steward.
            // - Private attachment withdrawn while workspace-referenced attachment detached & retained.
            type DeleteCheck = (
                bool,
                bool,
                bool,
                bool,
                bool,
                i64,
                i64,
                bool,
                String,
                String,
                Option<String>,
                bool,
                bool,
                bool,
            );
            let check: DeleteCheck = sqlx::query_as(
                "SELECT
                    EXISTS(SELECT FROM app.memory_documents d JOIN app.memory_write_receipts r
                        ON (r.wid,r.memory_document_id)=(d.wid,d.id)
                        WHERE d.wid=$1 AND d.id='doc-del-priv' AND d.status='deleted' AND d.title=''
                          AND d.content_hash=repeat('0',64) AND d.book_id IS NULL
                          AND NOT EXISTS(SELECT FROM app.memory_content c WHERE c.wid=$1 AND c.document_id=d.id)
                          AND NOT EXISTS(SELECT FROM app.memory_document_versions v WHERE v.wid=$1 AND v.document_id=d.id)
                          AND NOT EXISTS(SELECT FROM app.memory_vectors v WHERE v.wid=$1 AND v.ref_id=d.id)),
                    EXISTS(SELECT FROM app.memory_documents WHERE wid=$1 AND id='doc-del-ws' AND status='active' AND bot_id IS NULL),
                    EXISTS(SELECT FROM app.memory_documents WHERE wid=$1 AND id='doc-del-ws-book' AND status='active' AND bot_id IS NULL),
                    EXISTS(SELECT FROM app.workspace_memories WHERE wid=$1 AND id='note-del-priv' AND status='deleted' AND content=''),
                    EXISTS(SELECT FROM app.workspace_memories WHERE wid=$1 AND id='note-del-ws' AND status='active' AND bot_id IS NULL),
                    (SELECT count(*) FROM app.assistant_memories WHERE wid=$1 AND bot_id='b-del' AND id<>'topic-user-del'),
                    (SELECT count(*) FROM app.conversation_episodes WHERE wid=$1 AND bot_id='b-del'),
                    EXISTS(SELECT FROM app.assistant_memories WHERE wid=$1 AND id='mem-keep-1' AND status='active'),
                    (SELECT refs_json FROM app.assistant_memories WHERE wid=$1 AND id='topic-user-del'),
                    (SELECT refs_json FROM app.assistant_memory_versions WHERE wid=$1 AND id='topic-user-del' AND version=1),
                    (SELECT maintainer FROM app.assistant_topics WHERE wid=$1 AND topic_id='topic-user-del'),
                    EXISTS(SELECT FROM app.user_topic_access WHERE wid=$1 AND topic_id='topic-user-del' AND principal='b-keep' AND role='steward'),
                    NOT EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND id='a-del-priv'),
                    EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND id='a-del-ws' AND bot_id IS NULL)",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(check.0, "private doc must be scrubbed with receipt intact");
            assert!(check.1, "standalone workspace doc must survive with bot_id=NULL");
            assert!(check.2, "workspace book doc must survive with bot_id=NULL");
            assert!(check.3, "private note must be scrubbed");
            assert!(check.4, "shared workspace note must survive with bot_id=NULL");
            assert_eq!(check.5, 0, "all 71 bot-private memories must be deleted");
            assert_eq!(check.6, 0, "all bot episodes must be deleted");
            assert!(check.7, "other bot private memory must be untouched");
            assert!(
                !check.8.contains("m-del-1") && check.8.contains("m-keep-1"),
                "topic refs_json={}",
                check.8
            );
            assert!(
                !check.9.contains("m-del-1") && check.9.contains("m-keep-1"),
                "version refs_json={}",
                check.9
            );
            assert!(check.10.is_none(), "deleted bot maintainer must be cleared");
            assert!(check.11, "b-keep must be elected replacement steward");
            assert!(check.12, "private-only memory attachment must be withdrawn");
            assert!(check.13, "workspace-referenced attachment must be retained");

            // Workspace core_memory survived while its ref to doc-del-priv was stripped.
            let ws_core: String = sqlx::query_scalar(
                "SELECT content FROM app.assistant_core_memory WHERE wid=$1 AND scope='workspace' AND bot_id=''",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!ws_core.contains("doc-del-priv") && ws_core.contains("doc-keep-priv"));

            // 5. Reset memory path: replacement inherits memory settings (with reset cursors),
            //    user topic stewardship/attribution, and topic access, while old private docs scrub cleanly.
            let reset_history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-reset")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let access = links
                .authorize(&mut tx, Action::Preview, Some("b-reset"))
                .await
                .unwrap();
            let rprev = tx
                .preview_bot(links.as_ref(), &access, "reset_memory", "b-reset", reset_history)
                .await
                .unwrap();
            assert_eq!(rprev.counts.memories, 1);
            let rop = tx
                .execute_bot(links.as_ref(), &log, "reset-d27-op", &rprev.preview_id, None)
                .await
                .unwrap();
            let fresh = rop.replacement_id.expect("replacement bot created");
            tx.commit().await.unwrap();

            for _ in 0..60 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let Some(work) = tx.next_cleanup().await.unwrap() else {
                    break;
                };
                tx.clean_bot(&prod, &work).await.unwrap();
                tx.commit().await.unwrap();
            }
            let rdone = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_operation("reset-d27-op", links.as_ref())
                .await
                .unwrap();
            assert_eq!(rdone.status, "completed");

            let (fresh_set_ok, fresh_topic_ok, fresh_access_ok, old_doc_deleted): (
                bool,
                bool,
                bool,
                bool,
            ) = sqlx::query_as(
                "SELECT
                    EXISTS(SELECT FROM app.assistant_memory_settings WHERE wid=$1 AND bot_id=$2
                        AND enabled=1 AND model='m-reset' AND daily_budget=80000 AND cursor_seq=0),
                    EXISTS(SELECT FROM app.assistant_topics t JOIN app.assistant_memories m
                        ON (m.wid,m.id)=(t.wid,t.topic_id)
                        WHERE t.wid=$1 AND t.topic_id='topic-user-reset' AND t.owner='user'
                          AND t.bot_id=$2 AND t.maintainer=$2 AND m.bot_id=$2),
                    EXISTS(SELECT FROM app.user_topic_access WHERE wid=$1 AND topic_id='topic-user-reset'
                        AND principal=$2 AND role='steward'),
                    EXISTS(SELECT FROM app.memory_documents WHERE wid=$1 AND id='doc-reset-priv' AND status='deleted')",
            )
            .bind(db.wid)
            .bind(&fresh)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(fresh_set_ok, "replacement must inherit memory settings with reset cursor");
            assert!(fresh_topic_ok, "replacement must inherit user topic ownership & maintainer");
            assert!(fresh_access_ok, "replacement must inherit user_topic_access");
            assert!(old_doc_deleted, "old bot private doc must be scrubbed");

            // 6. External bot deletion clears workspace_memory_settings.organizer_bot_id.
            let ext_history = store
                .read(&ctx)
                .await
                .unwrap()
                .bot_preview_history("b-ext")
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let ext_access = links
                .authorize(&mut tx, Action::Preview, Some("b-ext"))
                .await
                .unwrap();
            let ext_prev = tx
                .preview_bot(links.as_ref(), &ext_access, "delete", "b-ext", ext_history)
                .await
                .unwrap();
            tx.execute_bot(links.as_ref(), &log, "del-ext-op", &ext_prev.preview_id, None)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let org_after: Option<String> = sqlx::query_scalar(
                "SELECT organizer_bot_id FROM app.workspace_memory_settings WHERE wid=$1 AND id=1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(org_after.is_none());

            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }
}
