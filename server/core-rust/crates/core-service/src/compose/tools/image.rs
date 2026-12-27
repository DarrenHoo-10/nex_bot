use super::*;
use crate::domains::models::PreparedImage;
use core_domain::domains::models::{self, network::Network};
use core_store::{Store, WriteTx, postgres::Outcome};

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

/// Prepares the paid image request inside the locked transaction, then executes
/// the HTTP POST outside any DB transaction (never auto-retrying on `unknown`)
/// and commits the encrypted attachment + assistant message in a short fenced write.
fn prepare_generate<'a>(
    svc: &'a Services,
    w: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        let call_id = op.call_id.clone();
        let task = op.task.clone();
        let args = json!(op.args);
        let prepared = async {
            let book = tx.selection_book(None).await?;
            let network = Network::Public { exceptions: vec![] };
            let request = PreparedImage::prepare(&book, &w.cipher, network, &args)?;
            let target = tx.image_target(task.clone()).await?;
            Ok::<_, CoreError>((request, target))
        }
        .await;
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                let (request, target) = match prepared {
                    Ok(v) => v,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                let model_id = request.model_id.clone();
                let model = request.model.clone();
                let stamp = request.stamp.clone();
                let (bytes, mime) = match request.send(&call.cancel).await {
                    Ok(img) => img,
                    Err((_, Outcome::RetryNotExecuted)) => return Ok(Dispatch::NotExecuted),
                    Err((_, Outcome::Unknown)) => return Ok(Dispatch::Unknown),
                    Err((e, _)) => return Ok(failed(call_id, e)),
                };
                let fence = match svc.job.claim(&svc.store, &call).await {
                    Ok(f) => f,
                    Err(_) => return Ok(Dispatch::Unknown),
                };
                let saved = async {
                    let mut tx = svc.store.write(&svc.job, &fence).await?;
                    tx.lock_workflow().await?;
                    if tx.image_target(task.clone()).await? != target {
                        tx.audit_run(
                            "model.image.discarded",
                            "image",
                            &call_id,
                            json!({"reason": "target_changed"}),
                        )
                        .await?;
                        tx.commit().await?;
                        return Err(models::error(409, "任务已停止或已切换，生成的图片已丢弃"));
                    }
                    let current = tx.selection_book(None).await?;
                    if !PreparedImage::matches_stamp(&current, &model_id, &stamp) {
                        tx.audit_run(
                            "model.image.discarded",
                            "image",
                            &call_id,
                            json!({"reason": "model_changed"}),
                        )
                        .await?;
                        tx.commit().await?;
                        return Err(models::error(
                            409,
                            "模型连接或生图选择已变化，生成的图片已丢弃",
                        ));
                    }
                    let id = super::super::models::save_image_in_tx(
                        &svc.files, &mut tx, &call_id, mime, &bytes,
                    )
                    .await?;
                    tx.commit().await?;
                    Ok::<_, CoreError>(id)
                }
                .await;
                match saved {
                    Ok(attachment_id) => Ok(delivered(
                        call_id,
                        json!({
                            "attachmentId": attachment_id,
                            "url": format!("/api/attachments/{attachment_id}"),
                            "modelId": model_id,
                            "model": model,
                            "mime": mime,
                        }),
                    )),
                    Err(e @ CoreError::Legacy { status: 409, .. }) => Ok(failed(call_id, e)),
                    Err(_) => Ok(Dispatch::Unknown),
                }
            })
        });
        Ok(send)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Verification},
        ports::Authorize,
    };
    use core_store::{
        Store,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};

    struct JobOnly(Uuid);
    impl GrantVerifier for JobOnly {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("workspace".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }

    async fn job_ctx(wid: Uuid) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            None,
            "LOCAL /tools".into(),
            "/tools",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        JobOnly(wid)
            .check(proof.signed(), "LOCAL", RouteId("/tools"), &call())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn image_models_lists_configured_openai_models() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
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

            struct NoBots;
            impl core_domain::domains::bots::AttachmentStatus<PgWrite> for NoBots {
                fn attachment_status<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, core_domain::domains::bots::AttachmentState> { Box::pin(async { Err(CoreError::MissingService) }) }
            }
            impl core_domain::domains::bots::Links<PgWrite> for NoBots {
                fn authorize<'a>(&'a self, _: &'a mut PgWrite, _: core_domain::domains::bots::Action, _: Option<&'a str>) -> Pending<'a, core_domain::domains::bots::Access> { Box::pin(async { Err(CoreError::Forbidden) }) }
                fn update<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: core_domain::domains::bots::Update<'a>) -> Pending<'a, ()> { Box::pin(async { Err(CoreError::Forbidden) }) }
                fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> { Box::pin(async { Ok(0) }) }
                fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, core_domain::domains::bots::Impact> { Box::pin(async { Err(CoreError::MissingService) }) }
                fn reserve_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> { Box::pin(async { Ok(false) }) }
            }
            let ws = Workspace {
                bots: Arc::new(NoBots),
                tools: Arc::new(Registry::new().unwrap()),
                origin: "http://127.0.0.1:8799".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(cipher),
                vault: Arc::new(VaultKey::from_root(&root, None).unwrap()),
                zone: "Asia/Shanghai".into(),
            };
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
}
