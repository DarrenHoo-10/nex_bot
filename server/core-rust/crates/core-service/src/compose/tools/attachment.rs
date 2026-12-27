use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::attachments as files;
use core_store::Store;

#[path = "pdf.rs"]
mod pdf;

const MAX_READ_CHARS: usize = 80_000;

pub(super) const ENTRIES: &[Entry] = &[stateful("attachment.read", Task, Direct, prepare)];

/// Authorizes the attachment in the locked transaction, then decrypts local or
/// OSS bytes outside the transaction and re-authorizes + vault-redacts before returning.
fn prepare<'a>(
    svc: &'a Services,
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        let call_id = op.call_id.clone();
        let bot = op.target.clone();
        let args = json!(op.args);
        let prepared = async {
            let file_id = files::text(args["attachmentId"].as_str(), 100)?;
            let row = tx
                .attachment(&file_id)
                .await?
                .ok_or_else(|| files::bad("附件不存在或不可访问"))?;
            if !super::super::attachments::visible_tx(tx, &row, Some(&bot)).await? {
                return Err(files::bad("附件不存在或不可访问"));
            }
            let blob = tx.attachment_blob(&file_id).await?;
            Ok::<_, CoreError>((file_id, row, blob))
        }
        .await;
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                let (file_id, row, blob) = match prepared {
                    Ok(v) => v,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                let bytes = match svc.files.bytes(blob, &row).await {
                    Ok(b) => b,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                let masks = match async {
                    let mut read = svc.store.read(&svc.job).await?;
                    svc.files.authorize(&mut read, &file_id, Some(&bot)).await?;
                    read.vault_masks(&svc.vault).await
                }
                .await
                {
                    Ok(m) => m,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                match format_file(&row, bytes, &masks).await {
                    Ok(result) => Ok(delivered(call_id, result)),
                    Err(e) => Ok(failed(call_id, e)),
                }
            })
        });
        Ok(send)
    })
}

async fn format_file(
    row: &files::Record,
    bytes: Vec<u8>,
    masks: &core_domain::domains::vault::Masks,
) -> Result<Value> {
    let sniffed = files::mime(&bytes);
    let mime = if sniffed.starts_with("image/") {
        sniffed
    } else {
        row.file.mime.as_str()
    };
    if mime == "image/gif" {
        return Ok(json!({
            "name": row.file.name,
            "mime": mime,
            "size": row.file.size,
            "note": "这是 GIF 动图，可在对话中播放和下载。",
        }));
    }
    if mime.starts_with("image/") {
        let encoded = STANDARD.encode(&bytes);
        let tainted =
            masks.contains(&encoded) || masks.contains(&String::from_utf8_lossy(&bytes));
        let images = if tainted {
            vec![]
        } else {
            vec![json!({"type": "image", "mimeType": mime, "data": encoded})]
        };
        return Ok(json!({"name": row.file.name, "images": images}));
    }
    if row.file.mime.starts_with("video/") {
        return Ok(json!({
            "name": row.file.name,
            "mime": row.file.mime,
            "size": row.file.size,
            "note": "这是视频附件，已在对话中渲染展示并支持播放和下载。",
        }));
    }
    let content = if row.file.mime == "application/pdf" || sniffed == "application/pdf" {
        pdf::extract_text(bytes).await?
    } else {
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(json!({
                "name": row.file.name,
                "error": "此格式暂不支持内容解析，可下载原文件",
            }));
        };
        if text.contains('\0') {
            return Ok(json!({
                "name": row.file.name,
                "error": "此格式暂不支持内容解析，可下载原文件",
            }));
        }
        text.to_owned()
    };
    let redacted = masks.redact(&content);
    let mut chars = redacted.chars();
    let sliced: String = chars.by_ref().take(MAX_READ_CHARS).collect();
    let truncated = chars.next().is_some();
    Ok(json!({
        "name": row.file.name,
        "text": sliced,
        "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Verification},
        domains::attachments::{Authorization, Record, References, Snapshot, Tool, upload},
        ports::Authorize,
    };
    use core_store::{
        WriteTx,
        domains::vault::Audit,
        postgres::{
            PgRead,
            fixture::{Database, call, isolated},
        },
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

    struct RealRefs;
    impl Authorization for RealRefs {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl References<PgRead, PgWrite> for RealRefs {
        fn visible<'a>(&'a self, tx: &'a mut PgRead, r: &'a Record, bot: Option<&'a str>) -> Pending<'a, bool> {
            Box::pin(super::super::super::attachments::visible(tx, r, bot))
        }
        fn retained<'a>(&'a self, tx: &'a mut PgWrite, r: &'a Record) -> Pending<'a, bool> {
            Box::pin(super::super::super::attachments::retained(tx, r))
        }
        fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> {
            Box::pin(tx.cli_bytes())
        }
        fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, k: &'a str) -> Pending<'a, bool> {
            Box::pin(tx.cli_object(k))
        }
        fn tool<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, Option<Tool>> {
            Box::pin(super::super::super::attachments::tool(tx, id))
        }
        fn snapshot<'a>(&'a self, tx: &'a mut PgRead, b: Option<&'a str>, p: &'a str) -> Pending<'a, Option<Snapshot>> {
            Box::pin(super::super::super::attachments::snapshot(tx, b, p))
        }
    }

    #[tokio::test]
    async fn attachment_read_redacts_secrets_and_denies_unbound_files() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [13u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let refs = Arc::new(RealRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files: files.clone(),
                models: std::sync::Weak::new(),
                connectors: std::sync::Weak::new(),
                feishu: None,
                finance: None,
                vault: vault.clone(),
            })
            .unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                     VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                     VALUES(app.current_wid(),'c1','b1','local-owner','personal','Main','open',1);
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id)
                     VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',1,1,9999999999999,'sess-1');",
            )
            .await;

            let up = upload(
                &json!({"botId": "b1", "name": "doc.txt", "data": STANDARD.encode("secret=fixture-att-secret ok")}),
                &cipher,
            )
            .unwrap();
            let fid = up.file.id.clone();
            let unbound = upload(
                &json!({"botId": "b1", "name": "draft.txt", "data": STANDARD.encode("draft")}),
                &cipher,
            )
            .unwrap();
            let draft_id = unbound.file.id.clone();

            let pdf_stream = "BT /F1 12 Tf 60 750 Td (PDF secret=fixture-att-secret ok) Tj ET";
            let pdf_bytes = format!(
                "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>\nendobj\n4 0 obj\n<< /Length {} >>\nstream\n{pdf_stream}\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
                pdf_stream.len()
            );
            let pdf_up = upload(
                &json!({"botId": "b1", "name": "note.pdf", "data": STANDARD.encode(&pdf_bytes)}),
                &cipher,
            )
            .unwrap();
            let pdf_id = pdf_up.file.id.clone();

            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.vault_create(
                &vault,
                &json!({
                    "scene": "Attachment Secret",
                    "form": {"fields": [{"key": "k", "label": "K", "type": "password"}]},
                    "values": {"k": "fixture-att-secret"},
                }),
                "user",
                &Audit::app("user", None),
            )
            .await
            .unwrap();
            tx.save_attachment(up, "sess-1", 0, None).await.unwrap();
            tx.save_attachment(pdf_up, "sess-1", 0, None).await.unwrap();
            tx.save_attachment(unbound, "sess-1", 0, None).await.unwrap();
            let mid = tx
                .publish_chat(core_store::domains::conversations::Publication {
                    bot: "b1",
                    role: "user",
                    kind: "message",
                    content: &format!("[doc.txt](/api/attachments/{fid}) [note.pdf](/api/attachments/{pdf_id})"),
                    source: "msg-att-1",
                    task: Some("t1"),
                    conversation: Some("c1"),
                    sender: None,
                })
                .await
                .unwrap();
            tx.bind_attachments(&[fid.clone(), pdf_id.clone()], "b1", "sess-1", &mid)
                .await
                .unwrap();
            tx.commit().await.unwrap();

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
                vault,
                zone: "Asia/Shanghai".into(),
            };

            let read_op = Operation {
                call_id: "call-read".into(),
                task: "t1".into(),
                action: "attachment.read".into(),
                args: json!({"action": "attachment.read", "attachmentId": fid})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &read_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected delivered");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert!(!res.result["text"].as_str().unwrap().contains("fixture-att-secret"));

            let pdf_op = Operation {
                call_id: "call-pdf".into(),
                task: "t1".into(),
                action: "attachment.read".into(),
                args: json!({"action": "attachment.read", "attachmentId": pdf_id})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &pdf_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected delivered pdf");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            let pdf_text = res.result["text"].as_str().unwrap();
            assert!(pdf_text.contains("[1]"));
            assert!(pdf_text.contains("PDF"));
            assert!(!pdf_text.contains("fixture-att-secret"));

            let denied_op = Operation {
                call_id: "call-draft".into(),
                args: json!({"action": "attachment.read", "attachmentId": draft_id})
                    .as_object()
                    .cloned()
                    .unwrap(),
                ..read_op
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &denied_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
        })
        .await;
    }
}
