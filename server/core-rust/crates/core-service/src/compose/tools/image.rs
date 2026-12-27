use super::*;
use core_domain::access::EffectKey;
use core_store::{ReadTx, Store, events::EffectState};

pub(super) const ENTRIES: &[Entry] = &[
    local("image.models", Task, Direct, list_models),
    stateful("image.generate", Task, Direct, prepare_generate),
];

fn list_models<'a>(
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    _: ToolContext<'a>,
) -> Pending<'a, Value> {
    Box::pin(async move {
        let book = tx.model_book(None).await?;
        let list: Vec<Value> = book
            .images()
            .into_iter()
            .map(|m| json!({"id": m["id"], "name": m["name"], "model": m["model"]}))
            .collect();
        Ok(json!({"models": list}))
    })
}

/// Delegates `image.generate` to D15 `Models::generate` outside the tool's
/// preparation transaction. D15 enforces outbox idempotency (never double-charging),
/// task-bound account authorization for the workspace job principal, and saves
/// already-paid images unless the task truly ended, the bot was deleted, or the
/// task's session was revoked.
fn prepare_generate<'a>(
    svc: &'a Services,
    _: &'a Workspace,
    _: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        let call_id = op.call_id.clone();
        let args = json!(op.args);
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                let Some(models) = svc.models.upgrade() else {
                    return Ok(failed(call_id, CoreError::MissingService));
                };
                let fence = match svc.job.claim(&svc.store, &call).await {
                    Ok(f) => f,
                    Err(_) => return Ok(Dispatch::NotExecuted),
                };
                let outcome = tokio::select! {
                    biased;
                    () = call.cancel.cancelled() => {
                        let started = match (
                            EffectKey::new("models.image", &call_id, "provider", 0),
                            svc.store.read(&svc.job).await,
                        ) {
                            (Ok(key), Ok(mut read)) => read.effect_state(&key).await.ok().flatten().is_some(),
                            _ => true,
                        };
                        return Ok(if started {
                            Dispatch::Unknown
                        } else {
                            Dispatch::NotExecuted
                        });
                    }
                    res = models.generate(&svc.store, &svc.job, &fence, &call_id, &args) => res,
                };
                match outcome {
                    Ok(img) => Ok(delivered(
                        call_id,
                        json!({
                            "attachmentId": img.attachment_id,
                            "url": format!("/api/attachments/{}", img.attachment_id),
                            "modelId": img.model_id,
                            "model": img.model,
                            "mime": img.mime,
                        }),
                    )),
                    Err(CoreError::UnknownEffect) => Ok(Dispatch::Unknown),
                    Err(e) => {
                        let state = match (
                            EffectKey::new("models.image", &call_id, "provider", 0),
                            svc.store.read(&svc.job).await,
                        ) {
                            (Ok(key), Ok(mut read)) => read.effect_state(&key).await.ok().flatten(),
                            _ => None,
                        };
                        match state {
                            Some(EffectState::Unknown | EffectState::Sending) => {
                                Ok(Dispatch::Unknown)
                            }
                            Some(EffectState::Ready) => Ok(Dispatch::NotExecuted),
                            _ if matches!(e, CoreError::Legacy { status: 503, .. }) => {
                                Ok(Dispatch::Unknown)
                            }
                            _ => Ok(failed(call_id, e)),
                        }
                    }
                }
            })
        });
        Ok(send)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        domains::{
            attachments::{Authorization, Record, References, Snapshot, Tool},
            models::{SessionCheck, network::Network},
        },
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        domains::identity::ModelLinks,
        postgres::{
            PgRead,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::internal::{RouteTarget, Target};
    use std::sync::atomic::Ordering;

    struct FixedGrant {
        wid: Uuid,
        principal: Principal,
        session: Option<String>,
    }
    impl GrantVerifier for FixedGrant {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.wid,
                    target: Target::Workspace,
                },
                self.principal.clone(),
                Default::default(),
                1,
                self.session.as_ref().map(|id| Session {
                    id: id.clone(),
                    version: 1,
                }),
            ))
        }
    }

    async fn ctx_for(wid: Uuid, principal: Principal, session: Option<&str>) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let sess = session.map(|id| Session {
            id: id.to_owned(),
            version: 1,
        });
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            sess.as_ref(),
            "LOCAL /tools".into(),
            "/tools",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        FixedGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(proof.signed(), "LOCAL", RouteId("/tools"), &call())
        .await
        .unwrap()
    }

    struct StubRefs;
    impl Authorization for StubRefs {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl References<PgRead, PgWrite> for StubRefs {
        fn visible<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a Record,
            _: Option<&'a str>,
        ) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a Record) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> {
            Box::pin(tx.cli_bytes())
        }
        fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, k: &'a str) -> Pending<'a, bool> {
            Box::pin(tx.cli_object(k))
        }
        fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<Tool>> {
            Box::pin(async { Ok(None) })
        }
        fn snapshot<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: Option<&'a str>,
            _: &'a str,
        ) -> Pending<'a, Option<Snapshot>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct StubSessionCheck {
        wid: Uuid,
        revoked: std::sync::Mutex<std::collections::HashSet<String>>,
    }
    impl StubSessionCheck {
        fn new(wid: Uuid) -> Self {
            Self {
                wid,
                revoked: Default::default(),
            }
        }
        fn revoke(&self, id: &str) {
            self.revoked.lock().unwrap().insert(id.to_owned());
        }
    }
    impl SessionCheck for StubSessionCheck {
        fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext) -> Pending<'a, ()> {
            Box::pin(async move {
                if !matches!(ctx.principal(), Principal::User(u) if u == "local-owner") {
                    return Err(CoreError::Forbidden);
                }
                let Some(sess) = ctx.session() else {
                    return Err(CoreError::Forbidden);
                };
                if self.revoked.lock().unwrap().contains(&sess.id) {
                    return Err(CoreError::Unauthorized);
                }
                Ok(())
            })
        }
        fn recheck_job<'a>(
            &'a self,
            ctx: &'a WorkspaceContext,
            auth: &'a core_domain::domains::models::ImageAuth,
        ) -> Pending<'a, ()> {
            use core_domain::domains::models::ImageAuth;
            Box::pin(async move {
                if !matches!(ctx.principal(), Principal::Job(n) if n == "workspace") {
                    return self.recheck(ctx).await;
                }
                if ctx.wid() != self.wid {
                    return Err(CoreError::Forbidden);
                }
                let (sessions, fallback) = match auth {
                    ImageAuth::User => return self.recheck(ctx).await,
                    ImageAuth::Channel => return Ok(()),
                    ImageAuth::Sessions(list) => (list.as_slice(), false),
                    ImageAuth::SessionsOrChannel(list) => (list.as_slice(), true),
                    ImageAuth::SharedFeishu { sessions, .. } => (sessions.as_slice(), false),
                };
                let revoked = self.revoked.lock().unwrap();
                if sessions.iter().any(|(id, _)| !revoked.contains(id)) || fallback {
                    Ok(())
                } else {
                    Err(CoreError::Unauthorized)
                }
            })
        }
    }

    fn dummy_workspace(root: &[u8; 32], cipher: WorkspaceCipher) -> Workspace {
        struct NoBots;
        impl core_domain::domains::bots::AttachmentStatus<PgWrite> for NoBots {
            fn attachment_status<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, core_domain::domains::bots::AttachmentState> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
        }
        impl core_domain::domains::bots::Links<PgWrite> for NoBots {
            fn authorize<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: core_domain::domains::bots::Action,
                _: Option<&'a str>,
            ) -> Pending<'a, core_domain::domains::bots::Access> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn update<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: core_domain::domains::bots::Update<'a>,
            ) -> Pending<'a, ()> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> {
                Box::pin(async { Ok(0) })
            }
            fn inspect<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
            ) -> Pending<'a, core_domain::domains::bots::Impact> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn reserve_object<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, bool> {
                Box::pin(async { Ok(false) })
            }
        }
        Workspace {
            bots: Arc::new(NoBots),
            tools: Arc::new(Registry::new().unwrap()),
            origin: "http://127.0.0.1:8799".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(cipher),
            vault: Arc::new(VaultKey::from_root(root, None).unwrap()),
            zone: "Asia/Shanghai".into(),
            allowed_private_model_hosts: vec![],
        }
    }

    #[tokio::test]
    async fn image_models_lists_configured_openai_models() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [14u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let api_key = cipher.encrypt("fixture-key").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','https://example.invalid','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','https://example.invalid','[\"gpt-image-1\"]',1);"
                ),
            )
            .await;

            let ws = dummy_workspace(&root, cipher);
            let reg = Registry::new().unwrap();
            let op = Operation {
                call_id: "img-1".into(),
                task: "t1".into(),
                action: "image.models".into(),
                args: json!({"action": "image.models"}).as_object().cloned().unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            let res = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &op,
                        bot: "b1".into(),
                        conversation: "c1".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(res.result["models"][0]["model"], "gpt-image-1");
        })
        .await;
    }

    #[tokio::test]
    async fn image_generate_saves_paid_result_without_live_lease_and_enforces_task_session() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [21u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let api_key = cipher.encrypt("fixture-image-key").unwrap();

            let (started_tx, mut started_rx) = tokio::sync::mpsc::channel(4);
            let release = Arc::new(tokio::sync::Notify::new());
            let rel_clone = release.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new().route(
                "/images/generations",
                post(move || {
                    let started_tx = started_tx.clone();
                    let rel = rel_clone.clone();
                    async move {
                        let _ = started_tx.send(()).await;
                        rel.notified().await;
                        Json(json!({"data": [{"b64_json": "iVBORw0KGgo="}]}))
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let far_future = i64::MAX / 2;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at) VALUES
                         (app.current_wid(),'sess-ok','personal','local-owner','native-v1',1,{far_future},NULL),
                         (app.current_wid(),'sess-revoked','personal','local-owner','native-v1',1,{far_future},1);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status) VALUES
                         (app.current_wid(),'b1','personal','local-owner','Helper','active'),
                         (app.current_wid(),'b-del','personal','local-owner','Gone','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES
                         (app.current_wid(),'b1','local-owner',1),
                         (app.current_wid(),'b-del','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c1','b1','local-owner','personal','Main','open',1),
                         (app.current_wid(),'c-del','b-del','local-owner','personal','Del','open',1),
                         (app.current_wid(),'c-rev','b1','local-owner','personal','Rev','open',1),
                         (app.current_wid(),'c-miss','b1','local-owner','personal','Miss','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                         (app.current_wid(),'rs1','c1','b1','local-owner','personal','k1','1','1','active',1),
                         (app.current_wid(),'rs-del','c-del','b-del','local-owner','personal','k2','1','1','active',1),
                         (app.current_wid(),'rs-rev','c-rev','b1','local-owner','personal','k3','1','1','active',1),
                         (app.current_wid(),'rs-miss','c-miss','b1','local-owner','personal','k4','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                         (app.current_wid(),'t-late','personal','b1','local-owner','c1','awaiting_approval',1,1,{far_future},'sess-ok'),
                         (app.current_wid(),'t-del','personal','b-del','local-owner','c-del','running',1,1,{far_future},'sess-ok'),
                         (app.current_wid(),'t-rev','personal','b1','local-owner','c-rev','running',1,1,{far_future},'sess-revoked'),
                         (app.current_wid(),'t-miss','personal','b1','local-owner','c-miss','running',1,1,{far_future},'sess-missing');
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                         (app.current_wid(),'run1','t-late','personal','local-owner','c1','b1','rs1',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'run-del','t-del','personal','local-owner','c-del','b-del','rs-del',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'run-rev','t-rev','personal','local-owner','c-rev','b1','rs-rev',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'run-miss','t-miss','personal','local-owner','c-miss','b1','rs-miss',1,'w1','c1',1,'gpt-test','active',1,NULL);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','{endpoint}','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','{endpoint}','[\"gpt-image-1\"]',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                         (app.current_wid(),'call-late','t-late','run1','personal','local-owner','c1','b1','rs1','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'run1'),
                         (app.current_wid(),'call-del','t-del','run-del','personal','local-owner','c-del','b-del','rs-del','e2','p2','image.generate','1','connector','b-del','{{}}','{{}}',repeat('b',64),'executing',1,'run-del'),
                         (app.current_wid(),'call-rev','t-rev','run-rev','personal','local-owner','c-rev','b1','rs-rev','e3','p3','image.generate','1','connector','b1','{{}}','{{}}',repeat('c',64),'executing',1,'run-rev'),
                         (app.current_wid(),'call-miss','t-miss','run-miss','personal','local-owner','c-miss','b1','rs-miss','e4','p4','image.generate','1','connector','b1','{{}}','{{}}',repeat('d',64),'executing',1,'run-miss');"
                ),
            )
            .await;

            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let auth = Arc::new(StubSessionCheck::new(db.wid));
            let links = ModelLinks {
                auth,
                events: super::super::models::events(files.clone()),
                network: Network::Local,
            };
            let models = Arc::new(domains::models::Models::new(
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                Arc::new(links),
                true,
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files: files.clone(),
                pdf: None,
                models: Arc::downgrade(&models),
                connectors: std::sync::Weak::new(),
                feishu: None,
                finance: None,
                vault,
            })
            .unwrap();
            let ws = dummy_workspace(&root, cipher);

            let make_op = |call_id: &str, task: &str, bot: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "image.generate".into(),
                args: json!({"action": "image.generate", "prompt": "a blue circle"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: bot.into(),
                version: 1,
            };

            // 1. Job principal succeeds even with NO live run_lease, task in awaiting_approval,
            //    and provider display_name changing mid-flight: paid image MUST be saved.
            let late_op = make_op("call-late", "t-late", "b1");
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &late_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let mutate = async {
                tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                db.seed(
                    &store,
                    &job,
                    &fence,
                    "UPDATE app.model_connections SET display_name='Renamed' WHERE id='c1';
                     UPDATE app.tasks SET status='queued' WHERE id='t-late';",
                )
                .await;
                release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, mutate);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected delivered paid image");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            let att_id = res.result["attachmentId"].as_str().unwrap().to_owned();
            let bound: Option<String> = sqlx::query_scalar(
                "SELECT message_id FROM app.chat_attachments WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&att_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(bound.is_some());

            // 2. Bot deleted while paid image is in flight -> cleanly discarded (409 + audit).
            let del_op = make_op("call-del", "t-del", "b-del");
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &del_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let delete_bot = async {
                tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                db.seed(
                    &store,
                    &job,
                    &fence,
                    "UPDATE app.bots SET status='deleted' WHERE id='b-del'",
                )
                .await;
                release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, delete_bot);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected failed discard delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            let del_att: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.chat_attachments WHERE wid=$1 AND bot_id='b-del'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(del_att, 0);
            let discard_audits: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.audit_records WHERE wid=$1 AND action='model.image.discarded' AND entity_id='call-del'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(discard_audits, 1);

            // 3. Revoked or missing task session, and arbitrary non-owner users, are forbidden.
            for (cid, tid) in [("call-rev", "t-rev"), ("call-miss", "t-miss")] {
                let bad_op = make_op(cid, tid, "b1");
                let mut tx = store.write(&job, &fence).await.unwrap();
                let send = reg.outbound(&ws, &mut tx, &bad_op).await.unwrap().unwrap();
                tx.commit().await.unwrap();
                let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                    panic!("expected forbidden failure for {cid}");
                };
                assert_eq!(res.outcome, ToolOutcome::Failed);
            }
            let intruder = ctx_for(db.wid, Principal::User("other-user".into()), Some("sess-ok")).await;
            let err = models
                .generate(
                    &store,
                    &intruder,
                    &fence,
                    "call-late",
                    &json!({"prompt": "nope"}),
                )
                .await
                .err()
                .unwrap();
            assert_eq!(err, CoreError::Forbidden);

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn non_native_tasks_require_live_owner_native_session_and_forgotten_tasks_discard_cleanly()
     {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [22u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let api_key = cipher.encrypt("fixture-image-key-2").unwrap();

            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits_srv = hits.clone();
            let (started_tx, mut started_rx) = tokio::sync::mpsc::channel(4);
            let release = Arc::new(tokio::sync::Notify::new());
            let rel_clone = release.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new().route(
                "/images/generations",
                post(move || {
                    let hits_srv = hits_srv.clone();
                    let started_tx = started_tx.clone();
                    let rel = rel_clone.clone();
                    async move {
                        hits_srv.fetch_add(1, Ordering::SeqCst);
                        let _ = started_tx.send(()).await;
                        rel.notified().await;
                        Json(json!({"data": [{"b64_json": "iVBORw0KGgo="}]}))
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let far_future = i64::MAX / 2;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at) VALUES
                         (app.current_wid(),'desktop-owner','personal','local-owner','local',1,{far_future},NULL);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                         VALUES(app.current_wid(),'b1','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c-loc','b1','local-owner','personal','Loc','open',1),
                         (app.current_wid(),'c-rt','b1','local-owner','personal','Rt','open',1),
                         (app.current_wid(),'c-ext','b1','local-owner','personal','Ext','open',1),
                         (app.current_wid(),'c-fgt','b1','local-owner','personal','Fgt','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                         (app.current_wid(),'rs-loc','c-loc','b1','local-owner','personal','k1','1','1','active',1),
                         (app.current_wid(),'rs-rt','c-rt','b1','local-owner','personal','k2','1','1','active',1),
                         (app.current_wid(),'rs-ext','c-ext','b1','local-owner','personal','k3','1','1','active',1),
                         (app.current_wid(),'rs-fgt','c-fgt','b1','local-owner','personal','k4','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                         (app.current_wid(),'t-loc','personal','b1','local-owner','c-loc','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-rt','personal','b1','local-owner','c-rt','running',1,1,{far_future},'routine'),
                         (app.current_wid(),'t-ext','personal','b1','local-owner','c-ext','running',1,1,{far_future},'external-bot'),
                         (app.current_wid(),'t-fgt','personal','b1','local-owner','c-fgt','running',1,1,{far_future},'routine');
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                         (app.current_wid(),'t-rt','b1','routine','rt-1'),
                         (app.current_wid(),'t-fgt','b1','routine','rt-fgt');
                     INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                         VALUES(app.current_wid(),'in-ext','personal','local-owner','b1','c-ext','t-ext','external-bot','ext-bot:1',1,'start','{{}}',repeat('e',64),'accepted',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                         (app.current_wid(),'r-loc','t-loc','personal','local-owner','c-loc','b1','rs-loc',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-rt','t-rt','personal','local-owner','c-rt','b1','rs-rt',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-ext','t-ext','personal','local-owner','c-ext','b1','rs-ext',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-fgt','t-fgt','personal','local-owner','c-fgt','b1','rs-fgt',1,'w1','c1',1,'gpt-test','active',1,NULL);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','{endpoint}','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','{endpoint}','[\"gpt-image-1\"]',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                         (app.current_wid(),'call-loc','t-loc','r-loc','personal','local-owner','c-loc','b1','rs-loc','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'r-loc'),
                         (app.current_wid(),'call-rt','t-rt','r-rt','personal','local-owner','c-rt','b1','rs-rt','e2','p2','image.generate','1','connector','b1','{{}}','{{}}',repeat('b',64),'executing',1,'r-rt'),
                         (app.current_wid(),'call-ext','t-ext','r-ext','personal','local-owner','c-ext','b1','rs-ext','e3','p3','image.generate','1','connector','b1','{{}}','{{}}',repeat('c',64),'executing',1,'r-ext'),
                         (app.current_wid(),'call-fgt','t-fgt','r-fgt','personal','local-owner','c-fgt','b1','rs-fgt','e4','p4','image.generate','1','connector','b1','{{}}','{{}}',repeat('d',64),'executing',1,'r-fgt');"
                ),
            )
            .await;

            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let auth = Arc::new(StubSessionCheck::new(db.wid));
            let links = ModelLinks {
                auth: auth.clone(),
                events: super::super::models::events(files.clone()),
                network: Network::Local,
            };
            let models = Arc::new(domains::models::Models::new(
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                Arc::new(links),
                true,
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: Arc::downgrade(&models),
                connectors: std::sync::Weak::new(),
                feishu: None,
                finance: None,
                vault,
            })
            .unwrap();
            let ws = dummy_workspace(&root, cipher);
            let make_op = |call_id: &str, task: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "image.generate".into(),
                args: json!({"action": "image.generate", "prompt": "a tree"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };

            // 1. With NO native-v1 owner session (only local desktop-owner), all three
            //    non-native tasks (local, routine, external-bot) are rejected before provider I/O.
            for (cid, tid) in [
                ("call-loc", "t-loc"),
                ("call-rt", "t-rt"),
                ("call-ext", "t-ext"),
            ] {
                let mut tx = store.write(&job, &fence).await.unwrap();
                let send = reg
                    .outbound(&ws, &mut tx, &make_op(cid, tid))
                    .await
                    .unwrap()
                    .unwrap();
                tx.commit().await.unwrap();
                let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                    panic!("expected rejected delivery for {cid}");
                };
                assert_eq!(res.outcome, ToolOutcome::Failed, "{cid}");
            }
            assert_eq!(hits.load(Ordering::SeqCst), 0);

            // 2. Add a live native-v1 owner session, start local desktop-owner image generation,
            //    then revoke that native-v1 session on G mid-flight -> RevokedImage discards it.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at)
                     VALUES(app.current_wid(),'native-1','personal','local-owner','native-v1',1,{far_future},NULL)"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-loc", "t-loc"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let revoke_mid = async {
                tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                auth.revoke("native-1");
                release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, revoke_mid);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected failed revoked delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            let reason: String = sqlx::query_scalar(
                "SELECT details_json::jsonb->>'reason' FROM app.audit_records WHERE wid=$1 AND action='model.image.discarded' AND entity_id='call-loc'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(reason, "session_revoked");

            // 3. With a second live native-v1 session alongside revoked native-1, routine succeeds.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at)
                     VALUES(app.current_wid(),'native-2','personal','local-owner','native-v1',1,{far_future},NULL)"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-rt", "t-rt"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let allow_rt = async {
                tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, allow_rt);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected succeeded routine delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);

            // 4. Forgotten task mid-flight cleanly discards paid image with reason='forgotten' (not Unknown).
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-fgt", "t-fgt"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let forget_mid = async {
                tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                db.seed(
                    &store,
                    &job,
                    &fence,
                    "INSERT INTO app.memory_forgotten_tasks(wid,task_id)
                     VALUES(app.current_wid(),'t-fgt')",
                )
                .await;
                release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, forget_mid);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected forgotten discard delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            let fgt_reason: String = sqlx::query_scalar(
                "SELECT details_json::jsonb->>'reason' FROM app.audit_records WHERE wid=$1 AND action='model.image.discarded' AND entity_id='call-fgt'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(fgt_reason, "forgotten");

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn derived_routine_and_external_bot_jobs_and_a2a_follow_lineage() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [23u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let api_key = cipher.encrypt("fixture-image-key-3").unwrap();

            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits_srv = hits.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new().route(
                "/images/generations",
                post(move || {
                    let hits_srv = hits_srv.clone();
                    async move {
                        hits_srv.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"data": [{"b64_json": "iVBORw0KGgo="}]}))
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let far_future = i64::MAX / 2;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at) VALUES
                         (app.current_wid(),'native-ok','personal','local-owner','native-v1',1,{far_future},NULL);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status) VALUES
                         (app.current_wid(),'b1','personal','local-owner','Helper','active'),
                         (app.current_wid(),'b2','personal','local-owner','Peer','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES
                         (app.current_wid(),'b1','local-owner',1),
                         (app.current_wid(),'b2','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c-rt','b1','local-owner','personal','Rt','open',1),
                         (app.current_wid(),'c-rt-job','b1','local-owner','personal','RtJob','open',1),
                         (app.current_wid(),'c-rt-a2a','b2','local-owner','personal','RtA2A','open',1),
                         (app.current_wid(),'c-ext','b1','local-owner','personal','Ext','open',1),
                         (app.current_wid(),'c-ext-job','b1','local-owner','personal','ExtJob','open',1),
                         (app.current_wid(),'c-ext-a2a','b2','local-owner','personal','ExtA2A','open',1),
                         (app.current_wid(),'c-forge-rt','b1','local-owner','personal','ForgeRt','open',1),
                         (app.current_wid(),'c-forge-ext','b1','local-owner','personal','ForgeExt','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                         (app.current_wid(),'rs-rt','c-rt','b1','local-owner','personal','k-rt','1','1','active',1),
                         (app.current_wid(),'rs-ext','c-ext','b1','local-owner','personal','k-ext','1','1','active',1),
                         (app.current_wid(),'rs-rt-job','c-rt-job','b1','local-owner','personal','k1','1','1','active',1),
                         (app.current_wid(),'rs-rt-a2a','c-rt-a2a','b2','local-owner','personal','k2','1','1','active',1),
                         (app.current_wid(),'rs-ext-job','c-ext-job','b1','local-owner','personal','k3','1','1','active',1),
                         (app.current_wid(),'rs-ext-a2a','c-ext-a2a','b2','local-owner','personal','k4','1','1','active',1),
                         (app.current_wid(),'rs-forge-rt','c-forge-rt','b1','local-owner','personal','k5','1','1','active',1),
                         (app.current_wid(),'rs-forge-ext','c-forge-ext','b1','local-owner','personal','k6','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,ended_at,authorized_session_id) VALUES
                         (app.current_wid(),'t-rt','personal','b1','local-owner','c-rt','succeeded',1,1,{far_future},2,'routine'),
                         (app.current_wid(),'t-rt-job','personal','b1','local-owner','c-rt-job','running',1,1,{far_future},NULL,'routine'),
                         (app.current_wid(),'t-rt-a2a','personal','b2','local-owner','c-rt-a2a','running',1,1,{far_future},NULL,'routine'),
                         (app.current_wid(),'t-ext','personal','b1','local-owner','c-ext','succeeded',1,1,{far_future},2,'external-bot'),
                         (app.current_wid(),'t-ext-job','personal','b1','local-owner','c-ext-job','running',1,1,{far_future},NULL,'external-bot'),
                         (app.current_wid(),'t-ext-a2a','personal','b2','local-owner','c-ext-a2a','running',1,1,{far_future},NULL,'external-bot'),
                         (app.current_wid(),'t-forge-rt','personal','b1','local-owner','c-forge-rt','running',1,1,{far_future},NULL,'routine'),
                         (app.current_wid(),'t-forge-ext','personal','b1','local-owner','c-forge-ext','running',1,1,{far_future},NULL,'external-bot');
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                         (app.current_wid(),'t-rt','b1','routine','rt-root'),
                         (app.current_wid(),'t-rt-job','b1','job','rt-job-link'),
                         (app.current_wid(),'t-ext-job','b1','job','ext-job-link'),
                         (app.current_wid(),'t-forge-rt','b1','job','forge-job-link');
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,todo_id,title,brief_json,source_key,created_at,legacy_seq) VALUES
                         (app.current_wid(),'job-rt','b1','c-rt-job','t-rt',NULL,'Rt Job','{{}}','src-job-rt',1,1),
                         (app.current_wid(),'job-ext','b1','c-ext-job','t-ext',NULL,'Ext Job','{{}}','src-job-ext',1,2),
                         (app.current_wid(),'job-forge','b1','c-forge-rt',NULL,NULL,'Unanchored','{{}}','src-job-forge',1,3);
                     INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                         VALUES(app.current_wid(),'in-ext','personal','local-owner','b1','c-ext','t-ext','external-bot','ext-bot:root',1,'start','{{}}',repeat('e',64),'accepted',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                         (app.current_wid(),'r-rt','t-rt','personal','local-owner','c-rt','b1','rs-rt',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-ext','t-ext','personal','local-owner','c-ext','b1','rs-ext',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-rt-job','t-rt-job','personal','local-owner','c-rt-job','b1','rs-rt-job',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-rt-a2a','t-rt-a2a','personal','local-owner','c-rt-a2a','b2','rs-rt-a2a',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-ext-job','t-ext-job','personal','local-owner','c-ext-job','b1','rs-ext-job',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-ext-a2a','t-ext-a2a','personal','local-owner','c-ext-a2a','b2','rs-ext-a2a',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-forge-rt','t-forge-rt','personal','local-owner','c-forge-rt','b1','rs-forge-rt',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-forge-ext','t-forge-ext','personal','local-owner','c-forge-ext','b1','rs-forge-ext',1,'w1','c1',1,'gpt-test','active',1,NULL);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','{endpoint}','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','{endpoint}','[\"gpt-image-1\"]',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                         (app.current_wid(),'a2a-call-rt','t-rt','r-rt','personal','local-owner','c-rt','b1','rs-rt','ea1','pa1','agent.delegate','1','connector','b2','{{}}','{{}}',repeat('1',64),'executing',1,'r-rt'),
                         (app.current_wid(),'a2a-call-ext','t-ext','r-ext','personal','local-owner','c-ext','b1','rs-ext','ea2','pa2','agent.delegate','1','connector','b2','{{}}','{{}}',repeat('2',64),'executing',1,'r-ext'),
                         (app.current_wid(),'call-rt-job','t-rt-job','r-rt-job','personal','local-owner','c-rt-job','b1','rs-rt-job','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'r-rt-job'),
                         (app.current_wid(),'call-rt-a2a','t-rt-a2a','r-rt-a2a','personal','local-owner','c-rt-a2a','b2','rs-rt-a2a','e2','p2','image.generate','1','connector','b2','{{}}','{{}}',repeat('b',64),'executing',1,'r-rt-a2a'),
                         (app.current_wid(),'call-ext-job','t-ext-job','r-ext-job','personal','local-owner','c-ext-job','b1','rs-ext-job','e3','p3','image.generate','1','connector','b1','{{}}','{{}}',repeat('c',64),'executing',1,'r-ext-job'),
                         (app.current_wid(),'call-ext-a2a','t-ext-a2a','r-ext-a2a','personal','local-owner','c-ext-a2a','b2','rs-ext-a2a','e4','p4','image.generate','1','connector','b2','{{}}','{{}}',repeat('d',64),'executing',1,'r-ext-a2a'),
                         (app.current_wid(),'call-forge-rt','t-forge-rt','r-forge-rt','personal','local-owner','c-forge-rt','b1','rs-forge-rt','e5','p5','image.generate','1','connector','b1','{{}}','{{}}',repeat('e',64),'executing',1,'r-forge-rt'),
                         (app.current_wid(),'call-forge-ext','t-forge-ext','r-forge-ext','personal','local-owner','c-forge-ext','b1','rs-forge-ext','e6','p6','image.generate','1','connector','b1','{{}}','{{}}',repeat('f',64),'executing',1,'r-forge-ext');
                     INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at) VALUES
                         (app.current_wid(),'a2a-rt','a2a-call-rt','t-rt','b1','b2','c-rt-a2a','t-rt-a2a','t-rt',1,'running','{{}}',1),
                         (app.current_wid(),'a2a-ext','a2a-call-ext','t-ext','b1','b2','c-ext-a2a','t-ext-a2a','t-ext',1,'running','{{}}',1);"
                ),
            )
            .await;

            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let auth = Arc::new(StubSessionCheck::new(db.wid));
            let links = ModelLinks {
                auth: auth.clone(),
                events: super::super::models::events(files.clone()),
                network: Network::Local,
            };
            let models = Arc::new(domains::models::Models::new(
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                Arc::new(links),
                true,
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: Arc::downgrade(&models),
                connectors: std::sync::Weak::new(),
                feishu: None,
                finance: None,
                vault,
            })
            .unwrap();
            let ws = dummy_workspace(&root, cipher);
            let make_op = |call_id: &str, task: &str, bot: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "image.generate".into(),
                args: json!({"action": "image.generate", "prompt": "a star"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: bot.into(),
                version: 1,
            };

            // 1. Background jobs and A2A subtasks derived from routine and external-bot
            //    succeed when a live native-v1 owner session exists.
            for (cid, tid, bot) in [
                ("call-rt-job", "t-rt-job", "b1"),
                ("call-rt-a2a", "t-rt-a2a", "b2"),
                ("call-ext-job", "t-ext-job", "b1"),
                ("call-ext-a2a", "t-ext-a2a", "b2"),
            ] {
                let mut tx = store.write(&job, &fence).await.unwrap();
                let send = reg
                    .outbound(&ws, &mut tx, &make_op(cid, tid, bot))
                    .await
                    .unwrap()
                    .unwrap();
                tx.commit().await.unwrap();
                let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                    panic!("expected succeeded derived delivery for {cid}");
                };
                assert_eq!(res.outcome, ToolOutcome::Succeeded, "{cid}");
            }
            assert_eq!(hits.load(Ordering::SeqCst), 4);

            // 2. Unanchored job claiming routine and forged external-bot without provenance
            //    are still rejected before hitting provider.
            for (cid, tid) in [
                ("call-forge-rt", "t-forge-rt"),
                ("call-forge-ext", "t-forge-ext"),
            ] {
                let mut tx = store.write(&job, &fence).await.unwrap();
                let send = reg
                    .outbound(&ws, &mut tx, &make_op(cid, tid, "b1"))
                    .await
                    .unwrap()
                    .unwrap();
                tx.commit().await.unwrap();
                let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                    panic!("expected rejected forged delivery for {cid}");
                };
                assert_eq!(res.outcome, ToolOutcome::Failed, "{cid}");
            }
            assert_eq!(hits.load(Ordering::SeqCst), 4);

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn shared_feishu_private_chat_requires_live_login_or_stock_and_edge_check() {
        use axum::http::StatusCode;
        use core_domain::domains::{
            finance::{self, Stock},
            shared_feishu::Link,
        };
        use core_wire::domains::{identity::CHECK, shared_feishu::COMMAND};
        use std::sync::atomic::AtomicBool;

        struct StubChannels;
        impl domains::feishu::Channels for StubChannels {
            fn private(&self, _: &str) -> Result<CancellationToken> {
                Err(CoreError::Forbidden)
            }
            fn scan<'a>(&'a self, _: &'a str, _: i64) -> Pending<'a, ()> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn profile<'a>(&'a self, _: &'a str) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn profile_asset<'a>(&'a self, _: &'a str) -> Pending<'a, Option<Vec<u8>>> {
                Box::pin(async { Ok(None) })
            }
            fn configured(&self) -> bool {
                false
            }
            fn judge<'a>(&'a self, _: &'a Value) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
        }
        struct FlagFinanceIdentity(Arc<AtomicBool>);
        impl finance::Identity for FlagFinanceIdentity {
            fn active<'a>(
                &'a self,
                _: Uuid,
                _: Option<&'a str>,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, ()> {
                let ok = self.0.load(Ordering::SeqCst);
                Box::pin(async move {
                    if ok {
                        Ok(())
                    } else {
                        Err(CoreError::Unauthorized)
                    }
                })
            }
            fn revoke<'a>(&'a self, _: Uuid, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceAssistant;
        impl finance::Assistant<PgRead, PgWrite> for NoFinanceAssistant {
            fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn summarize<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
                _: Value,
                _: i64,
            ) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn compact<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceReports;
        impl finance::Reports<PgWrite> for NoFinanceReports {
            fn stage<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a Value,
            ) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceManaged;
        impl finance::Managed for NoFinanceManaged {
            fn ownership<'a>(&'a self, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn quiesce<'a>(&'a self, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn resume<'a>(&'a self, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
        }

        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [24u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let api_key = cipher.encrypt("fixture-image-key-4").unwrap();
            let stock_lease = cipher.encrypt("fixture-stock-lease").unwrap();
            let far_future = i64::MAX / 2;

            // Mock image provider.
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits_srv = hits.clone();
            let img_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let img_endpoint = format!("http://{}", img_listener.local_addr().unwrap());
            let img_app = Router::new().route(
                "/images/generations",
                post(move || {
                    let hits_srv = hits_srv.clone();
                    async move {
                        hits_srv.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"data": [{"b64_json": "iVBORw0KGgo="}]}))
                    }
                }),
            );
            let img_srv =
                tokio::spawn(async move { axum::serve(img_listener, img_app).await.unwrap() });

            // Mock G (identity CHECK + shared Feishu COMMAND::Check).
            let native_live = Arc::new(AtomicBool::new(false));
            let feishu_live = Arc::new(AtomicBool::new(true));
            let edge_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let edge_addr = edge_listener.local_addr().unwrap();
            let native_flag = native_live.clone();
            let feishu_flag = feishu_live.clone();
            let edge_app = Router::new()
                .route(
                    CHECK,
                    post(move || {
                        let native_flag = native_flag.clone();
                        async move {
                            if native_flag.load(Ordering::SeqCst) {
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "owner": "local-owner",
                                        "session": {
                                            "session": "native-1",
                                            "version": 1,
                                            "expires": far_future,
                                            "revoked": null,
                                            "name": null,
                                            "machine": null,
                                            "internal": false,
                                        }
                                    })),
                                )
                            } else {
                                (StatusCode::UNAUTHORIZED, Json(json!({})))
                            }
                        }
                    }),
                )
                .route(
                    COMMAND,
                    post(move || {
                        let feishu_flag = feishu_flag.clone();
                        async move {
                            if feishu_flag.load(Ordering::SeqCst) {
                                (StatusCode::OK, Json(json!({"ok": true})))
                            } else {
                                (StatusCode::FORBIDDEN, Json(json!({"ok": false})))
                            }
                        }
                    }),
                );
            let edge_srv =
                tokio::spawn(async move { axum::serve(edge_listener, edge_app).await.unwrap() });

            // Mock Stock delegations/verify.
            let stock_live = Arc::new(AtomicBool::new(true));
            let stock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let stock_addr = stock_listener.local_addr().unwrap();
            let stock_flag = stock_live.clone();
            let stock_app = Router::new().route(
                "/api/v1/finance/delegations/verify",
                post(move || {
                    let stock_flag = stock_flag.clone();
                    async move {
                        if stock_flag.load(Ordering::SeqCst) {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "issuer": "https://id.example.invalid",
                                    "subject": "sub-owner",
                                    "delegationId": "grant-1",
                                    "instanceId": "inst-1",
                                    "coreId": "core-1",
                                    "expiresAt": far_future,
                                })),
                            )
                        } else {
                            (StatusCode::UNAUTHORIZED, Json(json!({"error": "revoked"})))
                        }
                    }
                }),
            );
            let stock_srv =
                tokio::spawn(async move { axum::serve(stock_listener, stock_app).await.unwrap() });

            let p2p_scope = r#"{"appId":"app-shared","tenantKey":"t-1","chatId":"chat-p2p","actorOpenId":"ou_owner","group":false,"bindingVersion":1,"identityVersion":1}"#;
            let grp_scope = r#"{"appId":"app-shared","tenantKey":"t-1","chatId":"chat-grp","actorOpenId":"ou_owner","group":true,"bindingVersion":1,"identityVersion":1}"#;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at) VALUES
                         (app.current_wid(),'desktop-owner','personal','local-owner','local',1,{far_future},NULL);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                         VALUES(app.current_wid(),'b1','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c-p1','b1','local-owner','personal','P1','open',1),
                         (app.current_wid(),'c-p2','b1','local-owner','personal','P2','open',1),
                         (app.current_wid(),'c-p3','b1','local-owner','personal','P3','open',1),
                         (app.current_wid(),'c-p4','b1','local-owner','personal','P4','open',1),
                         (app.current_wid(),'c-g1','b1','local-owner','personal','G1','open',1),
                         (app.current_wid(),'c-g2','b1','local-owner','personal','G2','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                         (app.current_wid(),'rs-p1','c-p1','b1','local-owner','personal','k1','1','1','active',1),
                         (app.current_wid(),'rs-p2','c-p2','b1','local-owner','personal','k2','1','1','active',1),
                         (app.current_wid(),'rs-p3','c-p3','b1','local-owner','personal','k3','1','1','active',1),
                         (app.current_wid(),'rs-p4','c-p4','b1','local-owner','personal','k4','1','1','active',1),
                         (app.current_wid(),'rs-g1','c-g1','b1','local-owner','personal','k5','1','1','active',1),
                         (app.current_wid(),'rs-g2','c-g2','b1','local-owner','personal','k6','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                         (app.current_wid(),'t-p1','personal','b1','local-owner','c-p1','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-p2','personal','b1','local-owner','c-p2','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-p3','personal','b1','local-owner','c-p3','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-p4','personal','b1','local-owner','c-p4','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-g1','personal','b1','local-owner','c-g1','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-g2','personal','b1','local-owner','c-g2','running',1,1,{far_future},'desktop-owner');
                     INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,version,enabled,binding) VALUES
                         (app.current_wid(),'app-shared','chat-p2p','p2p','ou_owner',1,1,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-grp','group','ou_owner',1,1,'{grp_scope}'::jsonb);
                     INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id,legacy_seq,binding) VALUES
                         (app.current_wid(),'app-shared','chat-p2p','m-p1','p2p','ou_owner','t-p1',1,'routed','c-p1',1,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-p2','p2p','ou_owner','t-p2',2,'routed','c-p2',2,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-p3','p2p','ou_owner','t-p3',3,'routed','c-p3',3,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-p4','p2p','ou_owner','t-p4',4,'routed','c-p4',4,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-grp','m-g1','group','ou_member','t-g1',5,'routed','c-g1',5,'{grp_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-grp','m-g2','group','ou_member','t-g2',6,'routed','c-g2',6,'{grp_scope}'::jsonb);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                         (app.current_wid(),'r-p1','t-p1','personal','local-owner','c-p1','b1','rs-p1',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-p2','t-p2','personal','local-owner','c-p2','b1','rs-p2',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-p3','t-p3','personal','local-owner','c-p3','b1','rs-p3',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-p4','t-p4','personal','local-owner','c-p4','b1','rs-p4',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-g1','t-g1','personal','local-owner','c-g1','b1','rs-g1',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-g2','t-g2','personal','local-owner','c-g2','b1','rs-g2',1,'w1','c1',1,'gpt-test','active',1,NULL);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','{img_endpoint}','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','{img_endpoint}','[\"gpt-image-1\"]',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                         (app.current_wid(),'call-p1','t-p1','r-p1','personal','local-owner','c-p1','b1','rs-p1','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'r-p1'),
                         (app.current_wid(),'call-p2','t-p2','r-p2','personal','local-owner','c-p2','b1','rs-p2','e2','p2','image.generate','1','connector','b1','{{}}','{{}}',repeat('b',64),'executing',1,'r-p2'),
                         (app.current_wid(),'call-p3','t-p3','r-p3','personal','local-owner','c-p3','b1','rs-p3','e3','p3','image.generate','1','connector','b1','{{}}','{{}}',repeat('c',64),'executing',1,'r-p3'),
                         (app.current_wid(),'call-p4','t-p4','r-p4','personal','local-owner','c-p4','b1','rs-p4','e4','p4','image.generate','1','connector','b1','{{}}','{{}}',repeat('d',64),'executing',1,'r-p4'),
                         (app.current_wid(),'call-g1','t-g1','r-g1','personal','local-owner','c-g1','b1','rs-g1','e5','p5','image.generate','1','connector','b1','{{}}','{{}}',repeat('e',64),'executing',1,'r-g1'),
                         (app.current_wid(),'call-g2','t-g2','r-g2','personal','local-owner','c-g2','b1','rs-g2','e6','p6','image.generate','1','connector','b1','{{}}','{{}}',repeat('f',64),'executing',1,'r-g2');"
                ),
            )
            .await;

            let ws = dummy_workspace(&root, cipher);
            let auth = Arc::new(WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: Key::new(&[31u8; 32]).unwrap(),
                outgoing: Key::new(&[32u8; 32]).unwrap(),
                endpoint: domains::identity::EdgeEndpoint::Loopback(edge_addr),
            });
            let shared_link = Link::new(
                RouteTarget {
                    wid: db.wid,
                    target: Target::Workspace,
                },
                1,
                auth.outgoing.clone(),
                auth.incoming.clone(),
                &edge_addr.to_string(),
            )
            .unwrap();
            let feishu = Arc::new(domains::feishu::Feishu {
                shared: Some(domains::feishu::SharedApp {
                    app: "app-shared".into(),
                    bot: "b1".into(),
                    open_id: "ou_bot".into(),
                    link: shared_link,
                }),
                cipher: WorkspaceCipher::from_root(&root, None).unwrap(),
                vault: VaultKey::from_root(&root, None).unwrap(),
                hooks: Arc::new(ws.clone()),
                channels: Arc::new(StubChannels),
                auth: auth.clone(),
            });
            let fin_id_ok = Arc::new(AtomicBool::new(true));
            let finance = Arc::new(domains::finance::Finance {
                stock: Stock::new(
                    &format!("http://{stock_addr}"),
                    "fixture-stock-service-token-0123456789abcdef".into(),
                    "inst-1".into(),
                    "core-1".into(),
                    None,
                )
                .unwrap(),
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                identity: Arc::new(FlagFinanceIdentity(fin_id_ok)),
                assistant: Arc::new(NoFinanceAssistant),
                chat: Arc::new(ws.clone()),
                reports: Arc::new(NoFinanceReports),
                managed: Arc::new(NoFinanceManaged),
                channel: Default::default(),
                renewal: Default::default(),
                history: Default::default(),
                verification: Default::default(),
                report_status: Default::default(),
            });
            let checks = super::super::models::ChannelChecks::default();
            checks.bind_feishu(&feishu);
            checks.bind_finance(&finance);

            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let links = ModelLinks {
                auth: Arc::new(super::super::models::session_check(
                    auth,
                    store.clone(),
                    checks,
                )),
                events: super::super::models::events(files.clone()),
                network: Network::Local,
            };
            let models = Arc::new(domains::models::Models::new(
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                Arc::new(links),
                true,
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: Arc::downgrade(&models),
                connectors: std::sync::Weak::new(),
                feishu: Some(Arc::downgrade(&feishu)),
                finance: Some(Arc::downgrade(&finance)),
                vault,
            })
            .unwrap();
            let make_op = |call_id: &str, task: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "image.generate".into(),
                args: json!({"action": "image.generate", "prompt": "a cloud"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };

            // 1. Shared Feishu p2p with local enabled=1 only (no native-v1, no Stock binding)
            //    must be rejected before hitting the image provider.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-p1", "t-p1"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed delivery without login or stock");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(hits.load(Ordering::SeqCst), 0);

            // 2. With valid Stock binding, if G has unbound the shared Feishu scope -> rejected.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,enabled,created_at)
                     VALUES(app.current_wid(),'conn-fin','Stock','','http','stock-finance',1,1);
                     INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                     VALUES(app.current_wid(),'inst-1','https://id.example.invalid','sub-owner','grant-1','{stock_lease}',{far_future},'conn-fin')"
                ),
            )
            .await;
            feishu_live.store(false, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-p2", "t-p2"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed delivery when G unbound shared feishu");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(hits.load(Ordering::SeqCst), 0);

            // 3. Shared Feishu p2p with live G binding + live Stock delegation -> succeeds.
            feishu_live.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-p3", "t-p3"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected succeeded delivery via stock bound owner");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(hits.load(Ordering::SeqCst), 1);

            // 4. Remove Stock binding; add live native-v1 login verified on G -> succeeds.
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "DELETE FROM app.stock_finance_bindings WHERE wid=app.current_wid();
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at)
                     VALUES(app.current_wid(),'native-1','personal','local-owner','native-v1',1,{far_future},NULL)"
                ),
            )
            .await;
            native_live.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-p4", "t-p4"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected succeeded delivery via live native-v1");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(hits.load(Ordering::SeqCst), 2);

            // 5. Shared Feishu group with no native-v1 / no Stock: succeeds when G claim is live,
            //    fails when G unbinds the claim.
            native_live.store(false, Ordering::SeqCst);
            stock_live.store(false, Ordering::SeqCst);
            feishu_live.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-g1", "t-g1"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected succeeded shared group delivery when G live");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(hits.load(Ordering::SeqCst), 3);

            feishu_live.store(false, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-g2", "t-g2"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed shared group delivery when G unbound");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(hits.load(Ordering::SeqCst), 3);

            img_srv.abort();
            edge_srv.abort();
            stock_srv.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn shared_feishu_stock_renewal_midflight_and_unreachable_preserve_paid_image() {
        use axum::http::{HeaderMap, StatusCode};
        use core_domain::domains::{
            finance::{self, Stock},
            shared_feishu::Link,
        };
        use core_wire::domains::shared_feishu::COMMAND;
        use std::sync::atomic::AtomicU8;

        struct StubChannels;
        impl domains::feishu::Channels for StubChannels {
            fn private(&self, _: &str) -> Result<CancellationToken> {
                Err(CoreError::Forbidden)
            }
            fn scan<'a>(&'a self, _: &'a str, _: i64) -> Pending<'a, ()> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn profile<'a>(&'a self, _: &'a str) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn profile_asset<'a>(&'a self, _: &'a str) -> Pending<'a, Option<Vec<u8>>> {
                Box::pin(async { Ok(None) })
            }
            fn configured(&self) -> bool {
                false
            }
            fn judge<'a>(&'a self, _: &'a Value) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
        }
        struct OkFinanceIdentity;
        impl finance::Identity for OkFinanceIdentity {
            fn active<'a>(
                &'a self,
                _: Uuid,
                _: Option<&'a str>,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn revoke<'a>(&'a self, _: Uuid, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceAssistant;
        impl finance::Assistant<PgRead, PgWrite> for NoFinanceAssistant {
            fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn summarize<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
                _: Value,
                _: i64,
            ) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn compact<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, String> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceReports;
        impl finance::Reports<PgWrite> for NoFinanceReports {
            fn stage<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a Value,
            ) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        struct NoFinanceManaged;
        impl finance::Managed for NoFinanceManaged {
            fn ownership<'a>(&'a self, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn quiesce<'a>(&'a self, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn resume<'a>(&'a self, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
        }

        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [25u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let api_key = cipher.encrypt("fixture-image-key-5").unwrap();
            let expired_lease = cipher.encrypt("expired-stock-lease").unwrap();
            let refresh_tok = cipher.encrypt("fixture-refresh-token").unwrap();
            let bg_renewed_lease = cipher.encrypt("background-renewed-lease").unwrap();
            let far_future = i64::MAX / 2;

            // Mock image provider with optional pause gate for mid-flight tests.
            let pause_img = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let pause_img_srv = pause_img.clone();
            let (img_started_tx, mut img_started_rx) = tokio::sync::mpsc::channel(4);
            let img_release = Arc::new(tokio::sync::Notify::new());
            let img_rel_srv = img_release.clone();
            let img_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let img_endpoint = format!("http://{}", img_listener.local_addr().unwrap());
            let img_app = Router::new().route(
                "/images/generations",
                post(move || {
                    let pause = pause_img_srv.clone();
                    let started = img_started_tx.clone();
                    let rel = img_rel_srv.clone();
                    async move {
                        if pause.load(Ordering::SeqCst) {
                            let _ = started.send(()).await;
                            rel.notified().await;
                        }
                        Json(json!({"data": [{"b64_json": "iVBORw0KGgo="}]}))
                    }
                }),
            );
            let img_srv =
                tokio::spawn(async move { axum::serve(img_listener, img_app).await.unwrap() });

            // Mock G (shared Feishu COMMAND::Check -> ok).
            let edge_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let edge_addr = edge_listener.local_addr().unwrap();
            let edge_app = Router::new().route(
                COMMAND,
                post(|| async { (StatusCode::OK, Json(json!({"ok": true}))) }),
            );
            let edge_srv =
                tokio::spawn(async move { axum::serve(edge_listener, edge_app).await.unwrap() });

            // Mock Stock (delegations/renew + delegations/verify with pause & status modes).
            let renew_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let renew_hits_srv = renew_hits.clone();
            let pause_verify = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let pause_verify_srv = pause_verify.clone();
            let (ver_started_tx, mut ver_started_rx) = tokio::sync::mpsc::channel(4);
            let ver_release = Arc::new(tokio::sync::Notify::new());
            let ver_rel_srv = ver_release.clone();
            // 0 = 200 ok, 1 = 401 revoked
            let verify_mode = Arc::new(AtomicU8::new(0));
            let verify_mode_srv = verify_mode.clone();

            let stock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let stock_addr = stock_listener.local_addr().unwrap();
            let stock_app = Router::new()
                .route(
                    "/api/v1/finance/delegations/renew",
                    post(move || {
                        let hits = renew_hits_srv.clone();
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "issuer": "https://id.example.invalid",
                                    "subject": "sub-owner",
                                    "delegationId": "grant-1",
                                    "instanceId": "inst-1",
                                    "coreId": "core-1",
                                    "delegationToken": "fresh-renewed-lease",
                                    "expiresAt": far_future,
                                })),
                            )
                        }
                    }),
                )
                .route(
                    "/api/v1/finance/delegations/verify",
                    post(move |headers: HeaderMap| {
                        let pause = pause_verify_srv.clone();
                        let started = ver_started_tx.clone();
                        let rel = ver_rel_srv.clone();
                        let mode = verify_mode_srv.clone();
                        async move {
                            if pause.swap(false, Ordering::SeqCst) {
                                let _ = started.send(()).await;
                                rel.notified().await;
                            }
                            let lease = headers
                                .get("x-finance-delegation")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            if mode.load(Ordering::SeqCst) == 1 || lease == "expired-stock-lease" {
                                (
                                    StatusCode::UNAUTHORIZED,
                                    [("connection", "close")],
                                    Json(json!({"error": "revoked"})),
                                )
                            } else {
                                (
                                    StatusCode::OK,
                                    [("connection", "close")],
                                    Json(json!({
                                        "issuer": "https://id.example.invalid",
                                        "subject": "sub-owner",
                                        "delegationId": "grant-1",
                                        "instanceId": "inst-1",
                                        "coreId": "core-1",
                                        "expiresAt": far_future,
                                    })),
                                )
                            }
                        }
                    }),
                );
            let stock_srv =
                tokio::spawn(async move { axum::serve(stock_listener, stock_app).await.unwrap() });

            let p2p_scope = r#"{"appId":"app-shared","tenantKey":"t-1","chatId":"chat-p2p","actorOpenId":"ou_owner","group":false,"bindingVersion":1,"identityVersion":1}"#;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,version,expires_at,revoked_at) VALUES
                         (app.current_wid(),'desktop-owner','personal','local-owner','local',1,{far_future},NULL);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                         VALUES(app.current_wid(),'b1','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c-ren','b1','local-owner','personal','Ren','open',1),
                         (app.current_wid(),'c-mid','b1','local-owner','personal','Mid','open',1),
                         (app.current_wid(),'c-rev','b1','local-owner','personal','Rev','open',1),
                         (app.current_wid(),'c-down','b1','local-owner','personal','Down','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                         (app.current_wid(),'rs-ren','c-ren','b1','local-owner','personal','k1','1','1','active',1),
                         (app.current_wid(),'rs-mid','c-mid','b1','local-owner','personal','k2','1','1','active',1),
                         (app.current_wid(),'rs-rev','c-rev','b1','local-owner','personal','k3','1','1','active',1),
                         (app.current_wid(),'rs-down','c-down','b1','local-owner','personal','k4','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                         (app.current_wid(),'t-ren','personal','b1','local-owner','c-ren','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-mid','personal','b1','local-owner','c-mid','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-rev','personal','b1','local-owner','c-rev','running',1,1,{far_future},'desktop-owner'),
                         (app.current_wid(),'t-down','personal','b1','local-owner','c-down','running',1,1,{far_future},'desktop-owner');
                     INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,version,enabled,binding)
                         VALUES(app.current_wid(),'app-shared','chat-p2p','p2p','ou_owner',1,1,'{p2p_scope}'::jsonb);
                     INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id,legacy_seq,binding) VALUES
                         (app.current_wid(),'app-shared','chat-p2p','m-ren','p2p','ou_owner','t-ren',1,'routed','c-ren',1,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-mid','p2p','ou_owner','t-mid',2,'routed','c-mid',2,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-rev','p2p','ou_owner','t-rev',3,'routed','c-rev',3,'{p2p_scope}'::jsonb),
                         (app.current_wid(),'app-shared','chat-p2p','m-down','p2p','ou_owner','t-down',4,'routed','c-down',4,'{p2p_scope}'::jsonb);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,enabled,created_at)
                         VALUES(app.current_wid(),'conn-fin','Stock','','http','stock-finance',1,1);
                     INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id,renewal)
                         VALUES(app.current_wid(),'inst-1','https://id.example.invalid','sub-owner','grant-1','{expired_lease}',1,'conn-fin','{refresh_tok}');
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at) VALUES
                         (app.current_wid(),'r-ren','t-ren','personal','local-owner','c-ren','b1','rs-ren',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-mid','t-mid','personal','local-owner','c-mid','b1','rs-mid',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-rev','t-rev','personal','local-owner','c-rev','b1','rs-rev',1,'w1','c1',1,'gpt-test','active',1,NULL),
                         (app.current_wid(),'r-down','t-down','personal','local-owner','c-down','b1','rs-down',1,'w1','c1',1,'gpt-test','active',1,NULL);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','{img_endpoint}','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','{img_endpoint}','[\"gpt-image-1\"]',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                         (app.current_wid(),'call-ren','t-ren','r-ren','personal','local-owner','c-ren','b1','rs-ren','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'r-ren'),
                         (app.current_wid(),'call-mid','t-mid','r-mid','personal','local-owner','c-mid','b1','rs-mid','e2','p2','image.generate','1','connector','b1','{{}}','{{}}',repeat('b',64),'executing',1,'r-mid'),
                         (app.current_wid(),'call-rev','t-rev','r-rev','personal','local-owner','c-rev','b1','rs-rev','e3','p3','image.generate','1','connector','b1','{{}}','{{}}',repeat('c',64),'executing',1,'r-rev'),
                         (app.current_wid(),'call-down','t-down','r-down','personal','local-owner','c-down','b1','rs-down','e4','p4','image.generate','1','connector','b1','{{}}','{{}}',repeat('d',64),'executing',1,'r-down');"
                ),
            )
            .await;

            let ws = dummy_workspace(&root, cipher);
            let auth = Arc::new(WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: Key::new(&[35u8; 32]).unwrap(),
                outgoing: Key::new(&[36u8; 32]).unwrap(),
                endpoint: domains::identity::EdgeEndpoint::Loopback(edge_addr),
            });
            let shared_link = Link::new(
                RouteTarget {
                    wid: db.wid,
                    target: Target::Workspace,
                },
                1,
                auth.outgoing.clone(),
                auth.incoming.clone(),
                &edge_addr.to_string(),
            )
            .unwrap();
            let feishu = Arc::new(domains::feishu::Feishu {
                shared: Some(domains::feishu::SharedApp {
                    app: "app-shared".into(),
                    bot: "b1".into(),
                    open_id: "ou_bot".into(),
                    link: shared_link,
                }),
                cipher: WorkspaceCipher::from_root(&root, None).unwrap(),
                vault: VaultKey::from_root(&root, None).unwrap(),
                hooks: Arc::new(ws.clone()),
                channels: Arc::new(StubChannels),
                auth: auth.clone(),
            });
            let finance = Arc::new(domains::finance::Finance {
                stock: Stock::new(
                    &format!("http://{stock_addr}"),
                    "fixture-stock-service-token-0123456789abcdef".into(),
                    "inst-1".into(),
                    "core-1".into(),
                    None,
                )
                .unwrap(),
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                identity: Arc::new(OkFinanceIdentity),
                assistant: Arc::new(NoFinanceAssistant),
                chat: Arc::new(ws.clone()),
                reports: Arc::new(NoFinanceReports),
                managed: Arc::new(NoFinanceManaged),
                channel: Default::default(),
                renewal: Default::default(),
                history: Default::default(),
                verification: Default::default(),
                report_status: Default::default(),
            });
            let checks = super::super::models::ChannelChecks::default();
            checks.bind_feishu(&feishu);
            checks.bind_finance(&finance);

            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let links = ModelLinks {
                auth: Arc::new(super::super::models::session_check(
                    auth,
                    store.clone(),
                    checks,
                )),
                events: super::super::models::events(files.clone()),
                network: Network::Local,
            };
            let models = Arc::new(domains::models::Models::new(
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                Arc::new(links),
                true,
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: Arc::downgrade(&models),
                connectors: std::sync::Weak::new(),
                feishu: Some(Arc::downgrade(&feishu)),
                finance: Some(Arc::downgrade(&finance)),
                vault,
            })
            .unwrap();
            let make_op = |call_id: &str, task: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "image.generate".into(),
                args: json!({"action": "image.generate", "prompt": "a mountain"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };

            // 1. Expired Stock lease is NOT treated as revoked: renews via Work::live and saves image.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-ren", "t-ren"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected renewed stock binding to succeed");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(renew_hits.load(Ordering::SeqCst), 1);

            // 2. Background renewal updates lease/expires_at mid-verification while keeping the
            //    same (grant_id, issuer, subject): still valid and saves the paid image.
            pause_verify.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-mid", "t-mid"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let bg_renew = async {
                tokio::time::timeout(Duration::from_secs(5), ver_started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                db.seed(
                    &store,
                    &job,
                    &fence,
                    &format!(
                        "UPDATE app.stock_finance_bindings
                         SET lease='{bg_renewed_lease}', expires_at={}
                         WHERE wid=app.current_wid() AND instance_id='inst-1'",
                        far_future + 60_000
                    ),
                )
                .await;
                ver_release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, bg_renew);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected background lease renewal mid-verify to succeed");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);

            // 3. Explicit revocation (Stock verify 401 mid-flight) discards via RevokedImage.
            pause_img.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-rev", "t-rev"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let revoke_mid = async {
                tokio::time::timeout(Duration::from_secs(5), img_started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                verify_mode.store(1, Ordering::SeqCst);
                img_release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, revoke_mid);
            let Dispatch::Delivered(res) = res.unwrap() else {
                panic!("expected explicit Stock revocation to discard");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            let rev_reason: String = sqlx::query_scalar(
                "SELECT details_json::jsonb->>'reason' FROM app.audit_records WHERE wid=$1 AND action='model.image.discarded' AND entity_id='call-rev'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(rev_reason, "session_revoked");

            // 4. Stock becomes unreachable mid-flight after image is billed: MUST NOT discard
            //    as Unauthorized; preserves paid effect as Dispatch::Unknown (0 discard audits).
            verify_mode.store(0, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-down", "t-down"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let inflight = send(call());
            let drop_stock = async {
                tokio::time::timeout(Duration::from_secs(5), img_started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                stock_srv.abort();
                let _ = stock_srv.await;
                img_release.notify_one();
            };
            let (res, _) = tokio::join!(inflight, drop_stock);
            assert!(
                matches!(res.unwrap(), Dispatch::Unknown),
                "unreachable Stock after paid image must preserve effect as Unknown, not discard"
            );
            let key = EffectKey::new("models.image", "call-down", "provider", 0).unwrap();
            let mut read = store.read(&job).await.unwrap();
            assert_eq!(read.effect_state(&key).await.unwrap(), Some(EffectState::Unknown));
            let discard_cnt: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.audit_records WHERE wid=$1 AND action='model.image.discarded' AND entity_id='call-down'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(discard_cnt, 0);

            img_srv.abort();
            edge_srv.abort();
        })
        .await;
    }
}
