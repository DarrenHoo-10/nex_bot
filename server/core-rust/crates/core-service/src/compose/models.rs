//! D15 model and image event callbacks (`running`, `audit`, `summary`,
//! `image_task`, `save_image`) for the workspace composition root.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::{
    attachments,
    models::{self, Pending},
};
use core_store::{
    ReadTx,
    domains::{conversations::Publication, identity::ModelEvents},
    postgres::PgWrite,
};
use serde_json::json;

pub(super) const SUMMARY_CHANGED: &str = "models.summary_changed";

/// Late-bound D19/D21 channel verifiers for `image.generate` job authorization.
#[derive(Clone, Default)]
pub(super) struct ChannelChecks {
    feishu: Arc<std::sync::OnceLock<std::sync::Weak<domains::feishu::Feishu>>>,
    finance: Arc<std::sync::OnceLock<std::sync::Weak<domains::finance::Finance>>>,
}

impl ChannelChecks {
    pub(super) fn bind_feishu(&self, feishu: &Arc<domains::feishu::Feishu>) {
        let _ = self.feishu.set(Arc::downgrade(feishu));
    }
    pub(super) fn bind_finance(&self, finance: &Arc<domains::finance::Finance>) {
        let _ = self.finance.set(Arc::downgrade(finance));
    }
}

/// Verifies `models::SessionCheck` for both direct owner requests and D08
/// workspace jobs, including shared/managed Feishu verification against G and
/// Stock managed owner authorization for private chats.
pub(super) struct SessionAuth {
    auth: Arc<WorkspaceAuth>,
    store: PgStore,
    channels: ChannelChecks,
}

pub(super) fn session_check(
    auth: Arc<WorkspaceAuth>,
    store: PgStore,
    channels: ChannelChecks,
) -> SessionAuth {
    SessionAuth {
        auth,
        store,
        channels,
    }
}

impl models::SessionCheck for SessionAuth {
    fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext) -> Pending<'a, ()> {
        models::SessionCheck::recheck(self.auth.as_ref(), ctx)
    }

    fn recheck_job<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        auth: &'a models::ImageAuth,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let models::ImageAuth::SharedFeishu {
                sessions,
                scope,
                private_chat,
            } = auth
            else {
                return models::SessionCheck::recheck_job(self.auth.as_ref(), ctx, auth).await;
            };
            if !matches!(ctx.principal(), core_domain::access::Principal::Job(name) if name == "workspace")
            {
                return models::SessionCheck::recheck(self.auth.as_ref(), ctx).await;
            }
            let (live, transient) = self.auth.check_job_sessions(ctx, sessions).await?;
            if live {
                return Ok(());
            }
            let parsed: core_wire::domains::shared_feishu::Scope =
                serde_json::from_value(scope.clone()).map_err(|_| CoreError::Forbidden)?;
            let Some(feishu) = self.channels.feishu.get().and_then(std::sync::Weak::upgrade) else {
                return Err(transient.unwrap_or(CoreError::Unauthorized));
            };
            match feishu.verify_scope(&parsed).await {
                Ok(()) => {}
                Err(
                    CoreError::Forbidden
                    | CoreError::Unauthorized
                    | CoreError::NotFound
                    | CoreError::Conflict
                    | CoreError::MissingService,
                ) => return Err(transient.unwrap_or(CoreError::Unauthorized)),
                Err(e) => return Err(e),
            }
            if !*private_chat && parsed.group {
                return Ok(());
            }
            let Some(finance) = self
                .channels
                .finance
                .get()
                .and_then(std::sync::Weak::upgrade)
            else {
                return Err(transient.unwrap_or(CoreError::Unauthorized));
            };
            match finance.authorize_bound_owner(&self.store, ctx).await {
                Ok(true) => Ok(()),
                Ok(false)
                | Err(
                    CoreError::Unauthorized
                    | CoreError::Forbidden
                    | CoreError::Identity {
                        status: 401 | 403,
                        ..
                    }
                    | CoreError::Legacy {
                        status: 401 | 403,
                        ..
                    },
                ) => Err(transient.unwrap_or(CoreError::Unauthorized)),
                Err(e) => Err(e),
            }
        })
    }
}

pub(super) struct Events {
    files: Arc<domains::attachments::Files>,
}

pub(super) fn events(files: Arc<domains::attachments::Files>) -> Events {
    Events { files }
}

pub(super) fn watch_summary_changes(
    state: &http::AppState,
    wid: Uuid,
    hub: domains::cli_sessions::Hub,
) -> Result<()> {
    let mut notices = state.store()?.subscribe();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                notice = notices.recv() => match notice {
                    Ok(n) if n.wid == wid && n.topic == SUMMARY_CHANGED => {
                        hub.notify_summary_settings_changed();
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    Ok(())
}

impl ModelEvents for Events {
    fn running<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool> {
        Box::pin(tx.model_connection_running(id))
    }

    fn changed<'a>(&'a self, tx: &'a mut PgWrite, change: models::Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            if let Some((action, id, detail)) = change.audit {
                let entity_type = if action.starts_with("model.image.") {
                    "image"
                } else {
                    "connection"
                };
                tx.audit_run(action, entity_type, id, detail).await?;
            }
            if let Some(conn) = change.summary {
                let settings = tx.cli_settings("summary-settings").await?;
                if let Some(selected) = settings["selection"]["connectionId"].as_str()
                    && conn.is_none_or(|id| id == selected)
                {
                    tx.notify_on_commit(SUMMARY_CHANGED);
                }
            }
            Ok(())
        })
    }

    fn image_task<'a>(&'a self, tx: &'a mut PgWrite, operation: &'a str) -> Pending<'a, String> {
        Box::pin(async move {
            let Some((task_id, _, _, _)) = tx.active_image_call(operation).await? else {
                return Err(CoreError::Forbidden);
            };
            Ok(task_id)
        })
    }

    fn save_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        _model_id: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    ) -> Pending<'a, String> {
        Box::pin(save_image_in_tx(&self.files, tx, operation, mime, bytes))
    }
}

pub(super) async fn save_image_in_tx(
    files: &domains::attachments::Files,
    tx: &mut PgWrite,
    operation: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<String> {
    tx.lock_workflow().await?;
    let Some((task_id, bot_id, conv_id, task_session)) = tx.active_image_call(operation).await?
    else {
        return Err(CoreError::Forbidden);
    };
    if let Some(existing) = tx.image_call_attachment(&bot_id, operation).await? {
        return Ok(existing);
    }
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return Err(CoreError::Invalid),
    };
    let session = if !task_session.is_empty() {
        task_session
    } else {
        tx.context()
            .session()
            .map(|s| s.id.clone())
            .unwrap_or_else(|| "system".into())
    };
    let upload = attachments::upload(
        &json!({
            "botId": bot_id,
            "name": format!("生成图片.{ext}"),
            "data": STANDARD.encode(bytes),
        }),
        &files.key,
    )?;
    let id = upload.file.id.clone();
    let cli = tx.cli_bytes().await?;
    let key = files.objects.as_ref().map(|o| o.key(&id)).transpose()?;
    tx.save_attachment(upload, &session, cli, key.as_deref())
        .await?;
    if key.is_some() {
        tx.notify_on_commit("attachments.objects");
    }
    let url = format!("/api/attachments/{id}");
    let content = format!("![生成图片]({url})\n\n[下载图片]({url})");
    let source = format!("image:{operation}");
    let message_id = tx
        .publish_chat(Publication {
            bot: &bot_id,
            role: "assistant",
            kind: "message",
            content: &content,
            source: &source,
            task: Some(&task_id),
            conversation: Some(&conv_id),
            sender: None,
        })
        .await?;
    tx.bind_attachments(std::slice::from_ref(&id), &bot_id, &session, &message_id)
        .await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        domains::attachments::{Authorization, Record, References, Snapshot, Tool},
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        postgres::{
            PgRead,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::internal::{RouteTarget, Target};

    struct TestGrant {
        wid: Uuid,
        principal: Principal,
        session: Option<String>,
    }
    impl GrantVerifier for TestGrant {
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
            "POST /api/connections/save".into(),
            "/api/connections/save",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        TestGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(
            proof.signed(),
            "POST",
            RouteId("/api/connections/save"),
            &call(),
        )
        .await
        .unwrap()
    }

    struct StubFilesPort;
    impl Authorization for StubFilesPort {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl References<PgRead, PgWrite> for StubFilesPort {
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
        fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool> {
            Box::pin(tx.cli_object(key))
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

    fn test_events() -> Events {
        let port = Arc::new(StubFilesPort);
        let key = WorkspaceCipher::from_root(&[3u8; 32], None).unwrap();
        events(Arc::new(domains::attachments::Files {
            key,
            objects: None,
            root: None,
            auth: port.clone(),
            references: port,
        }))
    }

    #[tokio::test]
    async fn running_audit_summary_and_image_callbacks_work() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let epoch = fence.epoch() as i64;
            let far_future = i64::MAX / 2;
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                         VALUES(app.current_wid(),'c1','b1','local-owner','personal','Main','open',1);
                     INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at)
                         VALUES(app.current_wid(),'rs1','c1','b1','local-owner','personal','k1','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id)
                         VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',1,1,9999999999999,'sess-1');
                     INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
                         VALUES(app.current_wid(),'c1','run1',1,'t1','rs1',{epoch},'cp1',0,{far_future},1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                         VALUES(app.current_wid(),'run1','t1','personal','local-owner','c1','b1','rs1',1,'w1','conn-live',1,'gpt-test','active',1,NULL),
                               (app.current_wid(),'run2','t1','personal','local-owner','c1','b1','rs1',2,'w1','conn-done',1,'gpt-test','ended',1,2);
                     INSERT INTO app.cli_summary_settings(wid,id,connection_id,model,version)
                         VALUES(app.current_wid(),1,'conn-live','gpt-test',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run)
                         VALUES(app.current_wid(),'call-img','t1','run1','personal','local-owner','c1','b1','rs1','e1','p1','image.generate','1','connector','b1','{{}}','{{}}',repeat('a',64),'executing',1,'run1');"
                ),
            )
            .await;

            let ev = test_events();
            let mut notices = store.subscribe();
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(ev.running(&mut tx, "conn-live").await.unwrap());
            assert!(!ev.running(&mut tx, "conn-done").await.unwrap());
            assert!(!ev.running(&mut tx, "conn-other").await.unwrap());

            // Summary notice only fires for the configured connection (or legacy default None).
            ev.changed(
                &mut tx,
                models::Change {
                    audit: Some((
                        "model.connection.update",
                        "conn-other",
                        json!({"provider": "openai", "enabled": true}),
                    )),
                    summary: Some(Some("conn-other")),
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            assert!(notices.try_recv().is_err());

            let mut tx = store.write(&job, &fence).await.unwrap();
            ev.changed(
                &mut tx,
                models::Change {
                    audit: Some((
                        "model.connection.update",
                        "conn-live",
                        json!({"provider": "openai", "enabled": true}),
                    )),
                    summary: Some(Some("conn-live")),
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let notice = notices.try_recv().unwrap();
            assert_eq!(notice.wid, db.wid);
            assert_eq!(notice.topic, SUMMARY_CHANGED);

            let audit_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.audit_records WHERE wid=$1 AND action='model.connection.update' AND entity_type='connection'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(audit_count, 2);

            // image_task + save_image bind generated PNG to an attachment and assistant message.
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert_eq!(ev.image_task(&mut tx, "call-img").await.unwrap(), "t1");
            assert!(ev.image_task(&mut tx, "call-missing").await.is_err());

            let png = b"\x89PNG\r\n\x1a\nfixture-png-bytes";
            let file_id = ev
                .save_image(&mut tx, "call-img", "conn-live:gpt-image", "image/png", png)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let bound: Option<String> = sqlx::query_scalar(
                "SELECT message_id FROM app.chat_attachments WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&file_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(bound.is_some());
        })
        .await;
    }
}
