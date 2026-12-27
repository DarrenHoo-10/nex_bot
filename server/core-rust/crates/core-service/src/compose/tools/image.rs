use super::*;
use core_domain::access::EffectKey;
use core_store::{ReadTx, Store, events::EffectState};

pub(super) const ENTRIES: &[Entry] = &[
    local("image.models", Task, Direct, list_models),
    stateful("image.generate", Task, Direct, prepare_generate),
];

fn list_models<'a>(_: &'a Workspace, tx: &'a mut PgWrite, _: ToolContext<'a>) -> Pending<'a, Value> {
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
                            (Ok(key), Ok(mut read)) => {
                                read.effect_state(&key).await.ok().flatten()
                            }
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
    use std::sync::atomic::{AtomicBool, Ordering};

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
        revoked: AtomicBool,
    }
    impl SessionCheck for StubSessionCheck {
        fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext) -> Pending<'a, ()> {
            Box::pin(async move {
                if !matches!(ctx.principal(), Principal::User(u) if u == "local-owner")
                    || ctx.session().is_none()
                {
                    return Err(CoreError::Forbidden);
                }
                if self.revoked.load(Ordering::SeqCst) {
                    return Err(CoreError::Unauthorized);
                }
                Ok(())
            })
        }
        fn recheck_job<'a>(
            &'a self,
            ctx: &'a WorkspaceContext,
            session: Option<(&'a str, i64)>,
        ) -> Pending<'a, ()> {
            Box::pin(async move {
                if !matches!(ctx.principal(), Principal::Job(n) if n == "workspace") {
                    return self.recheck(ctx).await;
                }
                if ctx.wid() != self.wid {
                    return Err(CoreError::Forbidden);
                }
                if session.is_some() && self.revoked.load(Ordering::SeqCst) {
                    return Err(CoreError::Unauthorized);
                }
                Ok(())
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
            let auth = Arc::new(StubSessionCheck {
                wid: db.wid,
                revoked: AtomicBool::new(false),
            });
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
}
