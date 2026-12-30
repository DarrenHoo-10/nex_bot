use super::*;
use axum::{Json, Router, routing::post};
use core_domain::{
    domains::{
        memory::{MemoryPorts, Reply as MemoryReply, Work},
        runtime::{Dependencies, Intent, Run, TOOLS},
        sync_push::now_ms,
    },
    legacy_digest::hash,
};
use core_store::{
    domains::{
        conversations::Publication,
        runtime::{Reply, ToolReceipt},
        vault::Audit,
    },
    postgres::{
        PgRead,
        fixture::{Database, call, isolated},
    },
};
use core_wire::runner::v1::ToolCall;
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

struct StubMemoryPorts;

impl MemoryPorts<PgRead, PgWrite> for StubMemoryPorts {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> MemoryReply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> MemoryReply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> MemoryReply<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, _: &'a Work) -> MemoryReply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn vec_bytes(values: [f32; 2]) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}

fn memory_config(cipher: &Arc<WorkspaceCipher>, allow_local: bool) -> Arc<Config> {
    Arc::new(Config {
        cipher: cipher.clone(),
        zone: Arc::new(core_domain::zone::Zone::parse("Asia/Shanghai").unwrap()),
        journal_state: Default::default(),
        allow_local,
        journal: PathBuf::new(),
        ports: Arc::new(StubMemoryPorts),
        erasers: None,
        chat: None,
    })
}

struct FindFixture {
    store: PgStore,
    ctx: WorkspaceContext,
    fence: WriteFence,
    workspace: Arc<Workspace>,
    _config: Option<Arc<Config>>,
}

impl FindFixture {
    async fn start(db: &Database, bind_memory_cfg: bool) -> Self {
        let store = db.store().await;
        let (ctx, mut ws) = fixture_workspace(store.clone(), db.wid).await;
        ws.zone = "Asia/Shanghai".into();
        let registry = Arc::new(Registry::new().unwrap());
        let config = if bind_memory_cfg {
            let cfg = memory_config(&ws.cipher, true);
            registry.bind_memory(store.clone(), &cfg).unwrap();
            Some(cfg)
        } else {
            None
        };
        ws.tools = registry;
        let workspace = Arc::new(ws);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let until = now_ms() + 300_000;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                r#"
                INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                INSERT INTO app.user_sessions VALUES(app.current_wid(),'sess-owner','personal','local-owner','native-v1',{until},NULL,1);
                INSERT INTO app.client_sessions VALUES(app.current_wid(),'sess-owner','MacBook',NULL);
                INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status) VALUES
                    (app.current_wid(),'b1','personal','local-owner','BotOne','active'),
                    (app.current_wid(),'b2','personal','local-owner','BotTwo','active');
                INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES
                    (app.current_wid(),'b1','local-owner','personal'),
                    (app.current_wid(),'b2','local-owner','personal')
                ON CONFLICT DO NOTHING;
                INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version) VALUES
                    (app.current_wid(),'b1','personal','local-owner','{{"inheritDefaults":true}}','ask',1),
                    (app.current_wid(),'b2','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
                INSERT INTO app.workspace_memory_settings(wid,id,enabled)
                    VALUES(app.current_wid(),1,1) ON CONFLICT DO NOTHING;
                INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES
                    (app.current_wid(),'b1',1,1),
                    (app.current_wid(),'b2',1,1)
                ON CONFLICT DO NOTHING;
                "#
            ),
        )
        .await;
        Self {
            store,
            ctx,
            fence,
            workspace,
            _config: config,
        }
    }

    async fn seed_task(
        &self,
        db: &Database,
        bot: &str,
        conv: &str,
        task: &str,
        run_id: &str,
        origin: &str,
        audience: Option<&str>,
    ) -> Run {
        let until = now_ms() + 300_000;
        let runtime_id = format!("rt-{run_id}");
        let root_id = format!("root-{conv}");
        let input_id = format!("in-{task}");
        let topic_sql = match audience {
            Some(aud) => format!(
                "INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                 VALUES(app.current_wid(),'{conv}','{bot}','{aud}','{{}}',1);"
            ),
            None => String::new(),
        };
        let session_id = if origin == "owner" { "sess-owner" } else { "" };
        db.seed(
            &self.store,
            &self.ctx,
            &self.fence,
            &format!(
                r#"
                INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
                    VALUES(app.current_wid(),'{conv}','{bot}','local-owner','open','personal',2);
                {topic_sql}
                INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                    VALUES(app.current_wid(),'{runtime_id}','personal','local-owner','{conv}','{bot}','{runtime_id}','1','1','active',100);
                INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id)
                    VALUES(app.current_wid(),'{task}','{bot}','local-owner','{conv}','running',1,{until},'personal',1,'{session_id}');
                INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                    VALUES(app.current_wid(),'{task}','{bot}','{origin}','src:{task}');
                INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                    VALUES(app.current_wid(),'{run_id}','{task}','personal','local-owner','{conv}','{bot}','{runtime_id}',1,'worker','conn',1,'model','active',1);
                INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                    VALUES(app.current_wid(),'{conv}',0,'{root_id}',1,'session_start','{{"model":"mock"}}',0);
                INSERT INTO app.session_branch VALUES(app.current_wid(),'{conv}','main','{root_id}','{root_id}');
                INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
                    VALUES(app.current_wid(),'{conv}',0,'{root_id}','mock','{{}}');
                INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
                    VALUES(app.current_wid(),'{conv}','{run_id}',1,'{task}','{runtime_id}',{},'cp-{run_id}',0,{until},1);
                INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                    VALUES(app.current_wid(),'{input_id}','personal','local-owner','{bot}','{conv}','{task}','{session_id}','client-{task}',1,'start','{{"text":"fixture"}}',repeat('a',64),'accepted',100);
                "#,
                self.fence.epoch()
            ),
        )
        .await;
        Run {
            id: run_id.into(),
            generation: 1,
            task: Some(task.into()),
            bot: bot.into(),
            conversation: conv.into(),
            runtime: runtime_id,
            deadline: until,
            through: 0,
        }
    }

    async fn stage_find(
        &self,
        db: &Database,
        run: &Run,
        args: Value,
    ) -> (String, core_store::postgres::Attempt, Operation, Outbound) {
        let id = Uuid::new_v4().to_string();
        let mut obj = args.as_object().cloned().unwrap();
        obj.insert("action".into(), json!("memory.find"));
        let proposal = ToolCall {
            call_id: id.clone(),
            provider_id: id.clone(),
            name: "broker".into(),
            arguments: obj.clone(),
        };
        let event = serde_json::to_string(&proposal)
            .unwrap()
            .replace('\'', "''");
        let conv = &run.conversation;
        let task = run.task.as_deref().unwrap();
        db.seed(
            &self.store,
            &self.ctx,
            &self.fence,
            &format!(
                "INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
                 SELECT app.current_wid(),'{conv}',max(seq)+1,'{id}',max(event_id) FILTER(WHERE seq=0),1,'tool_request','{event}',1
                 FROM app.session_event WHERE conversation_id='{conv}';
                 INSERT INTO app.runtime_proposal(wid,call_id,conversation_id,event_id,task_id,provider_id)
                 VALUES(app.current_wid(),'{id}','{conv}','{id}','{task}','{id}')"
            ),
        )
        .await;
        let intent = Intent {
            arguments: obj,
            action: "memory.find".into(),
            event: id.clone(),
            call: proposal,
        };
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        tx.propose(run, &intent, self.workspace.as_ref())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        let attempt = tx
            .claim_due(TOOLS, 1)
            .await
            .unwrap()
            .pop()
            .expect("memory.find outbox attempt");
        tx.commit().await.unwrap();
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        let op = tx
            .begin_effect(&attempt, self.workspace.as_ref())
            .await
            .unwrap()
            .expect("memory.find remote operation");
        let outbound = self
            .workspace
            .outbound(&mut tx, &op)
            .await
            .unwrap()
            .expect("memory.find outbound closure");
        tx.commit().await.unwrap();
        (id, attempt, op, outbound)
    }

    async fn run_find(&self, db: &Database, run: &Run, args: Value) -> ToolResult {
        let (id, attempt, op, outbound) = self.stage_find(db, run, args).await;
        let dispatch = outbound(call()).await.unwrap();
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &dispatch,
            mask: self.workspace.as_ref(),
        };
        self.store
            .register_result(&self.ctx, &self.fence, &receipt)
            .await
            .unwrap();
        let mut read = self.store.read(&self.ctx).await.unwrap();
        let Reply::Result(saved) = read.lookup_tool(run, &id).await.unwrap() else {
            panic!("expected committed memory.find result");
        };
        saved
    }

    async fn configure_providers(&self, url: &str, embed_ver: i64, rerank_ver: i64, enabled: bool) {
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        tx.save_memory_config(
            OWNER,
            &json!({
                "kind": "embedding",
                "version": embed_ver,
                "enabled": enabled,
                "baseUrl": if enabled { url } else { "" },
                "model": if enabled { "fixture" } else { "" },
                "dimensions": 2,
            }),
            None,
            None,
        )
        .await
        .unwrap();
        tx.save_memory_config(
            OWNER,
            &json!({
                "kind": "rerank",
                "version": rerank_ver,
                "enabled": enabled,
                "format": "cohere",
                "baseUrl": if enabled { url } else { "" },
                "model": if enabled { "fixture" } else { "" },
            }),
            None,
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn insert_vector(&self, db: &Database, pool: Pool, id: &str, values: [f32; 2]) {
        let mut read = self.store.read(&self.ctx).await.unwrap();
        let row = read
            .memory_rows(
                &Reader::owner(OWNER),
                pool,
                &Filter {
                    ids: &[id.to_owned()],
                    all: true,
                    exact: true,
                    ..Default::default()
                },
                1,
            )
            .await
            .unwrap()
            .pop()
            .expect("target row for vector");
        drop(read);
        let digest = hash(&row.embedding());
        let hex: String = vec_bytes(values)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let kind = pool.key();
        let escaped_id = id.replace('\'', "''");
        db.seed(
            &self.store,
            &self.ctx,
            &self.fence,
            &format!(
                "INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at)
                 VALUES(app.current_wid(),'{kind}','{escaped_id}','fixture',2,decode('{hex}','hex'),'{digest}',1)
                 ON CONFLICT(wid,kind,ref_id) DO UPDATE SET model=excluded.model,dims=excluded.dims,
                   vector=excluded.vector,content_hash=excluded.content_hash"
            ),
        )
        .await;
    }
}

#[test]
fn hybrid_fusion_ranks_bm25_vector_topic_and_rerank_thresholds() {
    let candidate = |id: &str, title: &str, content: &str, values: [f32; 2], fresh: bool| {
        let mut row = Row {
            pool: Pool::Document,
            id: id.into(),
            title: title.into(),
            content: content.into(),
            extra: json!({"scope": "workspace"}),
            version: 1,
            updated: 10,
            vector: Some(vec_bytes(values)),
            vector_hash: None,
        };
        if fresh {
            row.vector_hash = Some(hash(&row.embedding()));
        }
        row
    };
    let rows = vec![
        candidate("lex", "发布规范", "使用 release 分支发布", [0., 1.], true),
        candidate("sem", "灰度流程", "验证上线指标", [1., 0.], true),
        candidate("noise", "闲聊", "今天天气不错", [0.1, 1.], true),
        candidate("stale", "过期向量", "无关键词", [1., 0.], false),
    ];
    let qv = d27::Vector {
        model: "fixture".into(),
        values: vec![1., 0.],
    };
    let mut hits = fuse_routes(vec![rows.clone()], "发布规范", Some(&qv), &[], false);
    assert_eq!(hits.len(), 3);
    complete_hits(&mut hits, None);
    let ids: Vec<&str> = hits.iter().map(|h| h.row.id.as_str()).collect();
    assert_eq!(ids, vec!["lex", "sem"]);

    let mut reranked = fuse_routes(vec![rows], "发布规范", Some(&qv), &[], false);
    complete_hits(&mut reranked, Some(vec![0.25, 0.92, 0.4]));
    let ranked_ids: Vec<&str> = reranked.iter().map(|h| h.row.id.as_str()).collect();
    assert_eq!(ranked_ids, vec!["sem", "noise"]);
}

#[tokio::test]
async fn memory_find_hybrid_vector_rerank_scope_and_evidence() {
    isolated(|db| async move {
        let fx = FindFixture::start(&db, true).await;
        assert!(fx.workspace.tools.rule("memory.find").unwrap().remote);
        let run = fx
            .seed_task(&db, "b1", "c1", "t1", "r1", "owner", None)
            .await;

        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-semantic",
                "scope": "workspace",
                "title": "灰度守则",
                "content": "观测核心指标五分钟再放量",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-lexical",
                "scope": "workspace",
                "title": "发布清单",
                "content": "上线发布清单与回滚说明",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b2",
                "documentId": "doc-other-bot",
                "scope": "bot",
                "title": "发布清单私密",
                "content": "其他助手的私密发布清单，绝不能越权泄漏",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        let msg_id = tx
            .publish_chat(Publication {
                bot: "b1",
                role: "user",
                kind: "message",
                content: "上次我们聊过发布清单里的回滚步骤",
                source: "msg-find-1",
                task: Some("t1"),
                conversation: Some("c1"),
                sender: None,
            })
            .await
            .unwrap();
        tx.commit().await.unwrap();

        fx.insert_vector(&db, Pool::Document, "doc-semantic", [1., 0.])
            .await;
        fx.insert_vector(&db, Pool::Document, "doc-lexical", [0., 1.])
            .await;
        fx.insert_vector(&db, Pool::Document, "doc-other-bot", [1., 0.])
            .await;

        let rerank_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = rerank_seen.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/embeddings",
                post(|| async { Json(json!({"data": [{"index": 0, "embedding": [1.0, 0.0]}]})) }),
            )
            .route(
                "/rerank",
                post(move |Json(body): Json<Value>| {
                    let seen = seen_clone.clone();
                    async move {
                        let docs = body["documents"].as_array().cloned().unwrap_or_default();
                        let mut guard = seen.lock().unwrap();
                        let mut results = Vec::new();
                        for (idx, doc) in docs.iter().enumerate() {
                            let text = doc.as_str().unwrap_or_default().to_owned();
                            let score = if text.contains("灰度守则") {
                                0.95
                            } else if text.contains("发布清单") {
                                0.65
                            } else {
                                0.1
                            };
                            guard.push(text);
                            results.push(json!({"index": idx, "relevance_score": score}));
                        }
                        Json(json!({"results": results}))
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fx.configure_providers(&url, 0, 0, true).await;

        let res = fx
            .run_find(&db, &run, json!({"query": "发布清单"}))
            .await;
        assert_eq!(res.outcome, ToolOutcome::Succeeded);
        let hits = res.result["hits"].as_array().unwrap();
        let refs: Vec<&str> = hits
            .iter()
            .map(|h| h["ref"].as_str().unwrap())
            .collect();
        assert_eq!(refs, vec!["memory:doc-semantic", "memory:doc-lexical"]);
        assert!(hits[0]["excerpt"].as_str().unwrap().contains("观测核心指标"));
        assert_eq!(res.result["messages"].as_array().unwrap().len(), 1);
        assert_eq!(res.result["messages"][0]["id"], msg_id);
        assert!(
            res.result["hint"]
                .as_str()
                .unwrap()
                .contains("memory.open(ref)")
        );

        {
            let sent = rerank_seen.lock().unwrap();
            assert!(!sent.is_empty());
            assert!(
                sent.iter().all(|doc| !doc.contains("绝不能越权泄漏")),
                "cross-bot document must never enter rerank: {sent:?}"
            );
        }

        let used: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM app.assistant_memory_uses WHERE wid=$1 AND task_id='t1' ORDER BY message_id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert!(used.contains(&"document:doc-semantic".to_owned()));
        assert!(used.contains(&"document:doc-lexical".to_owned()));
        assert!(used.contains(&msg_id));
        assert!(!used.contains(&"document:doc-other-bot".to_owned()));
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn memory_find_degrades_to_local_lexical_on_timeout_failure_and_unconfigured() {
    isolated(|db| async move {
        let fx = FindFixture::start(&db, true).await;
        let run = fx
            .seed_task(&db, "b1", "c1", "t1", "r1", "owner", None)
            .await;

        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-fallback",
                "scope": "workspace",
                "title": "容灾手册",
                "content": "向量服务超时或报错时自动降级本地关键词检索",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // 1. Embedding hangs (> 2s timeout) and rerank fails with 500 -> lexical fallback succeeds.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/embeddings",
                post(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Json(json!({}))
                }),
            )
            .route(
                "/rerank",
                post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fx.configure_providers(&url, 0, 0, true).await;

        let degraded = fx.run_find(&db, &run, json!({"query": "容灾手册"})).await;
        assert_eq!(degraded.outcome, ToolOutcome::Succeeded);
        let hits = degraded.result["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["ref"], "memory:doc-fallback");
        server.abort();

        // 2. Providers explicitly disabled -> local lexical succeeds without network calls.
        fx.configure_providers("", 1, 1, false).await;
        let disabled = fx.run_find(&db, &run, json!({"query": "容灾手册"})).await;
        assert_eq!(disabled.outcome, ToolOutcome::Succeeded);
        assert_eq!(disabled.result["hits"][0]["ref"], "memory:doc-fallback");

        // 3. Invalid argument protocol error keeps the exact Chinese guidance message.
        let bad = fx
            .run_find(&db, &run, json!({"query": "memory:doc-fallback"}))
            .await;
        assert_eq!(bad.outcome, ToolOutcome::Failed);
        assert!(
            bad.result["error"]
                .as_str()
                .unwrap()
                .contains("memory.open(ref)")
        );
    })
    .await;

    // 4. Bare Registry without bound memory/services degrades cleanly to local lexical fallback.
    isolated(|db| async move {
        let fx = FindFixture::start(&db, false).await;
        let run = fx
            .seed_task(&db, "b1", "c1", "t1", "r1", "owner", None)
            .await;
        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-bare",
                "scope": "workspace",
                "title": "离线回退手册",
                "content": "未绑定检索服务时保持本地关键词查询",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let res = fx
            .run_find(&db, &run, json!({"query": "离线回退手册"}))
            .await;
        assert_eq!(res.outcome, ToolOutcome::Succeeded);
        assert_eq!(res.result["hits"][0]["ref"], "memory:doc-bare");

        let bad = fx
            .run_find(&db, &run, json!({"query": "memory:doc-bare"}))
            .await;
        assert_eq!(bad.outcome, ToolOutcome::Failed);
        assert!(
            bad.result["error"]
                .as_str()
                .unwrap()
                .contains("memory.open(ref)")
        );
    })
    .await;
}

#[tokio::test]
async fn memory_find_enforces_public_local_notes_and_project_scope() {
    isolated(|db| async move {
        let fx = FindFixture::start(&db, true).await;
        let priv_run = fx
            .seed_task(&db, "b1", "c-priv", "t-priv", "r-priv", "owner", None)
            .await;
        let pub_run = fx
            .seed_task(
                &db,
                "b1",
                "c-pub",
                "t-pub",
                "r-pub",
                "owner",
                Some("public"),
            )
            .await;
        let routine_run = fx
            .seed_task(&db, "b1", "c-rt", "t-rt", "r-rt", "routine", None)
            .await;

        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-l2",
                "scope": "workspace",
                "title": "群聊可见文档",
                "content": "公开制度说明",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-l3",
                "scope": "workspace",
                "title": "私密L3文档",
                "content": "仅私聊可见的机密内容",
                "accessLevel": "L3",
            }),
            None,
        )
        .await
        .unwrap();
        let normal_note = tx
            .memory_note(
                OWNER,
                "create",
                &json!({
                    "scope": "workspace",
                    "title": "普通工作笔记",
                    "content": "普通工作备忘",
                }),
                false,
            )
            .await
            .unwrap()["item"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let restricted_note = tx
            .memory_note(
                OWNER,
                "create",
                &json!({
                    "scope": "workspace",
                    "title": "体检记录备忘",
                    "content": "体检血压结果仅本地可见",
                }),
                false,
            )
            .await
            .unwrap()["item"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let alpha_note = tx
            .memory_note(
                OWNER,
                "create",
                &json!({
                    "scope": "project",
                    "project": "alpha",
                    "title": "Alpha项目笔记",
                    "content": "Alpha专属构建约束",
                }),
                false,
            )
            .await
            .unwrap()["item"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let beta_note = tx
            .memory_note(
                OWNER,
                "create",
                &json!({
                    "scope": "project",
                    "project": "beta",
                    "title": "Beta项目笔记",
                    "content": "Beta专属构建约束",
                }),
                false,
            )
            .await
            .unwrap()["item"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        tx.commit().await.unwrap();

        // Seed project books & matter pages for alpha and beta (plus an index page that must be skipped).
        db.seed(
            &fx.store,
            &fx.ctx,
            &fx.fence,
            r#"
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key) VALUES
                (app.current_wid(),'book-alpha','personal','local-owner','alpha','Alpha','','workspace','active',1,1,1,'alpha'),
                (app.current_wid(),'book-beta','personal','local-owner','beta','Beta','','workspace','active',1,1,1,'beta');
            INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level,book_id,page_slug) VALUES
                (app.current_wid(),'page-alpha','personal','local-owner','workspace','架构决议','memory/page-alpha',repeat('a',64),'{}','active',1,1,'L2','book-alpha','arch'),
                (app.current_wid(),'page-alpha-idx','personal','local-owner','workspace','目录','memory/page-alpha-idx',repeat('b',64),'{}','active',1,1,'L2','book-alpha','index'),
                (app.current_wid(),'page-beta','personal','local-owner','workspace','Beta决议','memory/page-beta',repeat('c',64),'{}','active',1,1,'L2','book-beta','arch');
            INSERT INTO app.memory_content(wid,document_id,content) VALUES
                (app.current_wid(),'page-alpha','采用异步分阶段检索方案'),
                (app.current_wid(),'page-alpha-idx','项目索引页不应命中'),
                (app.current_wid(),'page-beta','Beta独立方案不得泄漏');
            INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at) VALUES
                (app.current_wid(),'page-alpha','alpha','[]','',false,1,'[]','[]',1,'{}',1),
                (app.current_wid(),'page-beta','beta','[]','',false,1,'[]','[]',1,'{}',1);
            "#,
        )
        .await;

        for (pool, id) in [
            (Pool::Document, "doc-l2"),
            (Pool::Document, "doc-l3"),
            (Pool::Document, "page-alpha"),
            (Pool::Document, "page-alpha-idx"),
            (Pool::Document, "page-beta"),
            (Pool::Note, normal_note.as_str()),
            (Pool::Note, restricted_note.as_str()),
            (Pool::Note, alpha_note.as_str()),
            (Pool::Note, beta_note.as_str()),
        ] {
            fx.insert_vector(&db, pool, id, [1., 0.]).await;
        }

        let rerank_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = rerank_seen.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/embeddings",
                post(|| async { Json(json!({"data": [{"index": 0, "embedding": [1.0, 0.0]}]})) }),
            )
            .route(
                "/rerank",
                post(move |Json(body): Json<Value>| {
                    let seen = seen_clone.clone();
                    async move {
                        let docs = body["documents"].as_array().cloned().unwrap_or_default();
                        let mut guard = seen.lock().unwrap();
                        let mut results = Vec::new();
                        for (idx, doc) in docs.iter().enumerate() {
                            let text = doc.as_str().unwrap_or_default().to_owned();
                            let score = if text.contains("普通工作笔记")
                                || text.contains("群聊可见文档")
                            {
                                0.98
                            } else if text.contains("架构决议") || text.contains("Alpha项目笔记") {
                                0.95
                            } else {
                                0.85
                            };
                            guard.push(text);
                            results.push(json!({"index": idx, "relevance_score": score}));
                        }
                        Json(json!({"results": results}))
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fx.configure_providers(&url, 0, 0, true).await;

        // 1. Public topic: sees L2 doc only, never L3 doc or any note; project query rejected.
        let pub_res = fx
            .run_find(&db, &pub_run, json!({"query": "无关语义查询"}))
            .await;
        assert_eq!(pub_res.outcome, ToolOutcome::Succeeded);
        let pub_refs: Vec<&str> = pub_res.result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["ref"].as_str().unwrap())
            .collect();
        assert!(pub_refs.contains(&"memory:doc-l2"));
        assert!(!pub_refs.contains(&"memory:doc-l3"));
        assert!(!pub_refs.contains(&format!("memory:{normal_note}").as_str()));
        assert!(!pub_refs.contains(&format!("memory:{restricted_note}").as_str()));
        {
            let mut sent = rerank_seen.lock().unwrap();
            assert!(sent.iter().all(|s| !s.contains("仅私聊可见的机密内容")));
            assert!(sent.iter().all(|s| !s.contains("体检血压结果")));
            sent.clear();
        }
        let pub_proj = fx
            .run_find(
                &db,
                &pub_run,
                json!({"query": "方案", "project": "alpha"}),
            )
            .await;
        assert_eq!(pub_proj.outcome, ToolOutcome::Failed);
        assert!(
            pub_proj.result["error"]
                .as_str()
                .unwrap()
                .contains("群聊中不能查询项目记忆")
        );

        // 2. Routine task (local_notes=false): sees normal workspace note, never restricted or project notes; project query forbidden.
        let rt_res = fx
            .run_find(&db, &routine_run, json!({"query": "无关语义查询"}))
            .await;
        assert_eq!(rt_res.outcome, ToolOutcome::Succeeded);
        let rt_refs: Vec<&str> = rt_res.result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["ref"].as_str().unwrap())
            .collect();
        assert!(rt_refs.contains(&format!("memory:{normal_note}").as_str()));
        assert!(!rt_refs.contains(&format!("memory:{restricted_note}").as_str()));
        assert!(!rt_refs.contains(&format!("memory:{alpha_note}").as_str()));
        {
            let mut sent = rerank_seen.lock().unwrap();
            assert!(sent.iter().all(|s| !s.contains("体检血压结果")));
            assert!(sent.iter().all(|s| !s.contains("Alpha专属构建约束")));
            sent.clear();
        }
        let rt_proj = fx
            .run_find(
                &db,
                &routine_run,
                json!({"query": "方案", "project": "alpha"}),
            )
            .await;
        assert_eq!(rt_proj.outcome, ToolOutcome::Failed);

        // 3. Private local owner task with project="alpha": returns only alpha matter page + alpha note (via vector!).
        let proj_res = fx
            .run_find(
                &db,
                &priv_run,
                json!({"query": "完全不同的语义词", "project": "alpha"}),
            )
            .await;
        assert_eq!(proj_res.outcome, ToolOutcome::Succeeded);
        assert_eq!(proj_res.result["project"]["name"], "alpha");
        let items: Vec<&str> = proj_res.result["project"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["ref"].as_str().unwrap())
            .collect();
        assert!(items.contains(&"memory:page-alpha"));
        assert!(items.contains(&format!("memory:{alpha_note}").as_str()));
        assert!(!items.contains(&"memory:page-alpha-idx"));
        assert!(!items.contains(&"memory:page-beta"));
        assert!(!items.contains(&"memory:doc-l2"));
        assert!(!items.contains(&format!("memory:{beta_note}").as_str()));
        {
            let sent = rerank_seen.lock().unwrap();
            assert!(sent.iter().all(|s| !s.contains("Beta独立方案不得泄漏")));
            assert!(sent.iter().all(|s| !s.contains("Beta专属构建约束")));
            assert!(sent.iter().all(|s| !s.contains("项目索引页不应命中")));
        }

        let used: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM app.assistant_memory_uses WHERE wid=$1 AND task_id='t-priv'",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert!(used.contains(&"document:page-alpha".to_owned()));
        assert!(!used.contains(&"document:page-beta".to_owned()));
        server.abort();
    })
    .await;
}

#[tokio::test]
async fn memory_find_rechecks_in_flight_revocation_and_sanitizes_vault_secrets() {
    isolated(|db| async move {
        let fx = FindFixture::start(&db, true).await;
        let pub_run = fx
            .seed_task(
                &db,
                "b1",
                "c-pub",
                "t-pub",
                "r-pub",
                "owner",
                Some("public"),
            )
            .await;
        let priv_run = fx
            .seed_task(&db, "b1", "c-priv", "t-priv", "r-priv", "owner", None)
            .await;

        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.vault_create(
            &fx.workspace.vault,
            &json!({
                "scene": "Find Secret",
                "form": {"fields": [{"key": "k", "label": "K", "type": "password"}]},
                "values": {"k": "vault-fixture-token-998877"},
            }),
            "user",
            &Audit::app("user", None),
        )
        .await
        .unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-revoke",
                "scope": "workspace",
                "title": "将要撤回的公开文档",
                "content": "撤回前处于 L2",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        fx.insert_vector(&db, Pool::Document, "doc-revoke", [1., 0.])
            .await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let embed_calls = Arc::new(AtomicUsize::new(0));
        let rerank_docs = Arc::new(Mutex::new(Vec::<String>::new()));

        let e_notify = entered.clone();
        let r_notify = release.clone();
        let e_calls = embed_calls.clone();
        let r_docs = rerank_docs.clone();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/embeddings",
                post(move || {
                    let calls = e_calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"data": [{"index": 0, "embedding": [1.0, 0.0]}]}))
                    }
                }),
            )
            .route(
                "/rerank",
                post(move |Json(body): Json<Value>| {
                    let entered = e_notify.clone();
                    let release = r_notify.clone();
                    let seen = r_docs.clone();
                    async move {
                        let query = body["query"].as_str().unwrap_or_default().to_owned();
                        let docs = body["documents"].as_array().cloned().unwrap_or_default();
                        {
                            let mut g = seen.lock().unwrap();
                            for d in &docs {
                                g.push(d.as_str().unwrap_or_default().to_owned());
                            }
                        }
                        if query.contains("撤回") {
                            entered.notify_one();
                            release.notified().await;
                        }
                        let results: Vec<_> = (0..docs.len())
                            .map(|idx| json!({"index": idx, "relevance_score": 0.95}))
                            .collect();
                        Json(json!({"results": results}))
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fx.configure_providers(&url, 0, 0, true).await;

        // 1. Revoke L2 -> L3 while rerank is in flight: must not hold DB tx across rerank,
        //    must drop revoked document in final recheck, and must record zero evidence for it.
        let (_, _, _, outbound) = fx
            .stage_find(&db, &pub_run, json!({"query": "将要撤回的公开文档"}))
            .await;
        let revoke = async {
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            db.seed(
                &fx.store,
                &fx.ctx,
                &fx.fence,
                "UPDATE app.memory_documents SET access_level='L3' WHERE id='doc-revoke'",
            )
            .await;
            release.notify_one();
        };
        let (dispatch, ()) = tokio::join!(outbound(call()), revoke);
        let Dispatch::Delivered(res) = dispatch.unwrap() else {
            panic!("expected delivered result");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded);
        assert!(res.result["hits"].as_array().unwrap().is_empty());
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.assistant_memory_uses WHERE wid=$1 AND task_id='t-pub' AND message_id='document:doc-revoke')",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!recorded);

        // 2. Safe query hitting a doc containing a Vault secret: rerank sees redacted text only,
        //    and final tool output never exposes the raw secret.
        let mut tx = fx.store.write(&fx.ctx, &fx.fence).await.unwrap();
        tx.memory_document_write(
            OWNER,
            &json!({
                "botId": "b1",
                "documentId": "doc-secret",
                "scope": "workspace",
                "title": "部署手册",
                "content": "执行部署时携带凭据 vault-fixture-token-998877 进行测试",
                "accessLevel": "L2",
            }),
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        fx.insert_vector(&db, Pool::Document, "doc-secret", [1., 0.])
            .await;
        rerank_docs.lock().unwrap().clear();
        let doc_res = fx
            .run_find(&db, &priv_run, json!({"query": "部署手册"}))
            .await;
        assert_eq!(doc_res.outcome, ToolOutcome::Succeeded);
        assert!(
            !doc_res.result.to_string().contains("vault-fixture-token-998877"),
            "tool output leaked vault secret: {}",
            doc_res.result
        );
        {
            let sent = rerank_docs.lock().unwrap();
            assert!(!sent.is_empty());
            assert!(
                sent.iter()
                    .all(|d| !d.contains("vault-fixture-token-998877")),
                "rerank payload leaked vault secret: {sent:?}"
            );
        }

        // 3. Query containing a Vault secret: never sent to embed or rerank, local lexical still works and redacts output.
        let before_embed = embed_calls.load(Ordering::SeqCst);
        rerank_docs.lock().unwrap().clear();
        let secret_q = fx
            .run_find(
                &db,
                &priv_run,
                json!({"query": "vault-fixture-token-998877"}),
            )
            .await;
        assert_eq!(secret_q.outcome, ToolOutcome::Succeeded);
        assert_eq!(embed_calls.load(Ordering::SeqCst), before_embed);
        assert!(rerank_docs.lock().unwrap().is_empty());
        assert!(!secret_q.result.to_string().contains("vault-fixture-token-998877"));
        server.abort();
    })
    .await;
}
