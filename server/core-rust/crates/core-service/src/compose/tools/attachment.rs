use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::attachments as files;
use core_store::{Store, domains::attachments::Blob};

const MAX_READ_CHARS: usize = 80_000;
const MAX_CHAT_IMAGE: usize = 10 * 1024 * 1024;

pub(super) const ENTRIES: &[Entry] = &[stateful("attachment.read", Task, Direct, prepare)];

pub enum ImageInput<'a> {
    Local(Option<&'a domains::attachments::Files>),
    Downloaded {
        row: &'a files::Record,
        key: &'a str,
        digest: &'a str,
        encoded: String,
    },
}

impl ImageInput<'_> {
    /// Called after the tool-specific source checks. Only an authorized
    /// remote attachment may defer the operation to the outbound lane.
    pub(super) async fn read(
        self,
        tx: &mut PgWrite,
        row: &files::Record,
    ) -> Result<Option<String>> {
        self.resolve(row, tx.attachment_blob(&row.file.id).await?)
            .await
    }

    async fn resolve(self, row: &files::Record, blob: Blob) -> Result<Option<String>> {
        match (self, blob) {
            (Self::Local(_), Blob::Remote { .. }) => Ok(None),
            (Self::Local(files), blob @ Blob::Local(_)) => files
                .ok_or(CoreError::MissingService)?
                .read_blob_base64(&row.file.id, blob, MAX_CHAT_IMAGE, Some(row.file.size))
                .await
                .map(Some),
            (
                Self::Downloaded {
                    row: old,
                    key,
                    digest,
                    encoded,
                },
                Blob::Remote {
                    key: current,
                    digest: hash,
                },
            ) if old.file == row.file
                && old.message == row.message
                && old.session == row.session
                && key == current
                && digest == hash =>
            {
                Ok(Some(encoded))
            }
            _ => Err(CoreError::Forbidden),
        }
    }
}

pub(super) async fn prepare_image(
    svc: &Services,
    w: &Workspace,
    tx: &mut PgWrite,
    op: &Operation,
    run: ChatImage,
) -> Result<Outbound> {
    use core_domain::domains::runtime::ToolRecheck;
    use core_store::{
        WriteTx, domains::runtime::ToolReceipt, postgres::registration::Registration,
    };

    let id = op
        .args
        .get("attachmentId")
        .and_then(Value::as_str)
        .ok_or(CoreError::Invalid)?
        .to_owned();
    let row = tx.attachment(&id).await?.ok_or(CoreError::Forbidden)?;
    let Blob::Remote { key, digest } = tx.attachment_blob(&id).await? else {
        return Err(CoreError::Conflict);
    };
    let attempt = tx.chat_image_attempt(op).await?;
    let fence = tx.fence().clone();
    let svc = svc.clone();
    let w = w.clone();
    let version = op.version;
    let hash = op.hash.clone();
    Ok(Box::new(move |call| {
        Box::pin(async move {
            call.check()?;
            let call_id = &attempt.payload_ref;
            let blob = Blob::Remote {
                key: key.clone(),
                digest: digest.clone(),
            };
            let prepared = async {
                let encoded = svc
                    .files
                    .read_blob_base64(&id, blob, MAX_CHAT_IMAGE, Some(row.file.size))
                    .await?;
                call.check()?;
                let mut tx = svc.store.write(&svc.job, &fence).await?;
                tx.lock_workflow().await?;
                let op = tx.operation(call_id).await?;
                if op.version != version || op.hash != hash {
                    return Err(CoreError::Forbidden);
                }
                w.recheck(&mut tx, &op).await?;
                if !matches!(
                    tx.check_group_tool(&w.bridge(), &op.task, &op.action, &json!(op.args))
                        .await?,
                    core_store::domains::groups::ToolPermission::Allowed
                ) {
                    return Err(CoreError::Forbidden);
                }
                let (bot, conversation, session) = tx.feishu_task_chat(&op.task).await?;
                let caller = tx.tool_caller(&op.task).await?;
                let private = caller.source.owner()
                    && !session.is_empty()
                    && tx.projected_version(&session).await?.is_some();
                let context = ToolContext {
                    operation: &op,
                    bot,
                    conversation,
                    session,
                    private,
                    source: caller.source,
                    public: caller.public,
                    channel: caller.channel,
                };
                let input = ImageInput::Downloaded {
                    row: &row,
                    key: &key,
                    digest: &digest,
                    encoded,
                };
                let result = run(&w, &mut tx, context, input)
                    .await?
                    .ok_or(CoreError::Conflict)?;
                let dispatch = delivered(call_id.clone(), result);
                // The driver registers this same observation after dispatch.
                // Its exact replay is idempotent, including after a lost ACK.
                ToolReceipt {
                    attempt: &attempt,
                    operation: &op,
                    result: &dispatch,
                    mask: &w,
                }
                .record(&mut tx)
                .await?;
                Ok((tx, dispatch))
            }
            .await;
            let (tx, dispatch) = match prepared {
                Ok(pair) => pair,
                Err(e) => return Ok(failed(call_id.clone(), e)),
            };
            call.check()?;
            tx.commit().await?;
            Ok(dispatch)
        })
    }))
}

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
        let task = op.task.clone();
        let args = json!(op.args);
        let prepared = async {
            let file_id = files::text(args["attachmentId"].as_str(), 100)?;
            let row = tx
                .attachment(&file_id)
                .await?
                .ok_or_else(|| files::bad("附件不存在或不可访问"))?;
            let Some(evidence) =
                super::super::attachments::visible_for_task_evidence(tx, &row, &bot, &task).await?
            else {
                return Err(files::bad("附件不存在或不可访问"));
            };
            if !evidence.is_empty() {
                tx.memory_tool_evidence(&task, &evidence).await?;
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
                    let current = read
                        .attachment(&file_id)
                        .await?
                        .ok_or_else(|| files::bad("附件不存在或不可访问"))?;
                    if !super::super::attachments::visible_for_task(
                        &mut read, &current, &bot, &task,
                    )
                    .await?
                    {
                        return Err(files::bad("附件不存在或不可访问"));
                    }
                    read.vault_masks(&svc.vault).await
                }
                .await
                {
                    Ok(m) => m,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                match format_file(&row, bytes, &masks, svc.pdf.as_deref(), &call).await {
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
    pdf: Option<&super::runtime::PdfReader>,
    call: &Call,
) -> Result<Value> {
    let sniffed = files::mime(&bytes);
    if sniffed == "image/gif" || row.file.mime == "image/gif" {
        return Ok(json!({
            "name": row.file.name,
            "mime": "image/gif",
            "size": row.file.size,
            "note": "这是 GIF 动图，可在对话中播放和下载。",
        }));
    }
    if sniffed.starts_with("video/") || row.file.mime.starts_with("video/") {
        let mime = if sniffed.starts_with("video/") {
            sniffed
        } else {
            row.file.mime.as_str()
        };
        return Ok(json!({
            "name": row.file.name,
            "mime": mime,
            "size": row.file.size,
            "note": "这是视频附件，已在对话中渲染展示并支持播放和下载。",
        }));
    }
    if core_domain::domains::runtime::media::allowed_image_mime(sniffed) {
        if bytes.len() > core_domain::domains::runtime::media::MAX_READ_IMAGE_BYTES {
            return Ok(json!({
                "name": row.file.name,
                "mime": sniffed,
                "size": bytes.len(),
                "error": "图片超过 5 MB，无法直接返回给模型，可下载原文件",
            }));
        }
        let encoded = STANDARD.encode(&bytes);
        let tainted = masks.contains(&encoded) || masks.contains(&String::from_utf8_lossy(&bytes));
        let images = if tainted {
            vec![]
        } else {
            vec![json!({"type": "image", "mimeType": sniffed, "data": encoded})]
        };
        return Ok(json!({
            "name": row.file.name,
            "mime": sniffed,
            "size": bytes.len(),
            "images": images,
        }));
    }
    if row.file.mime.starts_with("image/") {
        return Ok(json!({
            "name": row.file.name,
            "mime": row.file.mime,
            "size": row.file.size,
            "error": "此图片格式暂不支持模型直接查看，可下载原文件",
        }));
    }
    let (content, pre_truncated) =
        if row.file.mime == "application/pdf" || sniffed == "application/pdf" {
            let reader = pdf.ok_or_else(|| CoreError::Legacy {
                status: 503,
                message: "PDF 解析服务不可用".into(),
                code: Some("pdf_worker_unavailable"),
            })?;
            let extracted = reader.extract(&bytes, call).await?;
            (extracted.text, extracted.truncated)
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
            (text.to_owned(), false)
        };
    let redacted = masks.redact(&content);
    let mut chars = redacted.chars();
    let sliced: String = chars.by_ref().take(MAX_READ_CHARS).collect();
    let truncated = pre_truncated || chars.next().is_some();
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
    use core_runner::supervisor::Reaper;
    use core_store::{
        WriteTx,
        domains::vault::Audit,
        postgres::{
            PgRead,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::internal::{RouteTarget, Target};

    #[tokio::test]
    async fn remote_chat_image_is_deferred_and_bound_to_the_original_source() {
        let row = |message: &str| Record {
            file: core_wire::domains::attachments::File {
                id: "file".into(),
                bot_id: "bot".into(),
                name: "a.png".into(),
                mime: "image/png".into(),
                size: 3,
            },
            session: "session".into(),
            message: Some(message.into()),
        };
        let source = row("original");
        let remote = |digest: &str| Blob::Remote {
            key: "object".into(),
            digest: digest.into(),
        };
        let downloaded = || ImageInput::Downloaded {
            row: &source,
            key: "object",
            digest: "digest",
            encoded: "YWJj".into(),
        };
        assert_eq!(
            ImageInput::Local(None)
                .resolve(&source, remote("digest"))
                .await,
            Ok(None)
        );
        assert_eq!(
            downloaded().resolve(&source, remote("digest")).await,
            Ok(Some("YWJj".into()))
        );
        assert_eq!(
            downloaded().resolve(&source, remote("changed")).await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            downloaded().resolve(&row("other"), remote("digest")).await,
            Err(CoreError::Forbidden)
        );
    }

    fn test_node() -> PathBuf {
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        std::env::var_os("CORE_PI_NODE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
            .or_else(|| {
                std::env::var_os("PATH").and_then(|path| {
                    std::env::split_paths(&path)
                        .filter(|p| p.is_absolute())
                        .map(|p| p.join(name))
                        .find(|p| p.is_file())
                })
            })
            .expect("node executable required for PDF worker tests")
    }

    fn test_pdf_script() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runner/pdf.mjs")
            .canonicalize()
            .expect("pi-runner/pdf.mjs must exist")
    }

    fn build_pdf(objects: &[Vec<u8>], root_id: usize) -> Vec<u8> {
        let mut out = Vec::from(&b"%PDF-1.4\n"[..]);
        let mut offsets = Vec::with_capacity(objects.len());
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn chinese_pdf_fixture(ascii_note: &str) -> Vec<u8> {
        let stream =
            format!("BT /F2 12 Tf 60 750 Td (ABCD) Tj /F1 12 Tf 0 -20 Td ({ascii_note}) Tj ET");
        let cmap = concat!(
            "/CIDInit /ProcSet findresource begin\n",
            "12 dict begin\n",
            "begincmap\n",
            "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n",
            "/CMapName /Adobe-Identity-UCS def\n",
            "/CMapType 2 def\n",
            "1 begincodespacerange\n",
            "<00> <FF>\n",
            "endcodespacerange\n",
            "4 beginbfchar\n",
            "<41> <4E2D>\n",
            "<42> <6587>\n",
            "<43> <6D4B>\n",
            "<44> <8BD5>\n",
            "endbfchar\n",
            "endcmap\n",
            "CMapName currentdict /CMap defineresource pop\n",
            "end\n",
            "end"
        );
        build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> /Contents 4 0 R >>".to_vec(),
                format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()).into_bytes(),
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 7 0 R >>".to_vec(),
                format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()).into_bytes(),
            ],
            1,
        )
    }

    fn scanned_pdf_fixture() -> Vec<u8> {
        build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_vec(),
                b"<< /Length 0 >>\nstream\n\nendstream".to_vec(),
            ],
            1,
        )
    }

    fn malicious_huge_columns_pdf_fixture() -> Vec<u8> {
        // Valid RFC 1950 zlib encoding of empty bytes (0 bytes decompressed).
        const EMPTY_ZLIB: &[u8] = &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
        let mut obj4 = Vec::from(
            &b"<< /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 100000000000 /Colors 1 /BitsPerComponent 8 >> /Length 8 >>\nstream\n"[..],
        );
        obj4.extend_from_slice(EMPTY_ZLIB);
        obj4.extend_from_slice(b"\nendstream");
        build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_vec(),
                obj4,
            ],
            1,
        )
    }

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
        fn visible<'a>(
            &'a self,
            tx: &'a mut PgRead,
            r: &'a Record,
            bot: Option<&'a str>,
        ) -> Pending<'a, bool> {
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
        fn snapshot<'a>(
            &'a self,
            tx: &'a mut PgRead,
            b: Option<&'a str>,
            p: &'a str,
        ) -> Pending<'a, Option<Snapshot>> {
            Box::pin(super::super::super::attachments::snapshot(tx, b, p))
        }
    }

    #[tokio::test]
    async fn pdf_worker_handles_chinese_corrupt_malicious_columns_and_timeout_isolation() {
        let reaper = Reaper::new().unwrap();
        let node = test_node();
        let reader =
            super::super::runtime::PdfReader::new(node.clone(), test_pdf_script(), reaper.clone());

        // 1. Valid Chinese PDF
        let zh = reader
            .extract(&chinese_pdf_fixture("Hello PDF"), &call())
            .await
            .unwrap();
        assert!(zh.text.contains("[1]"), "got: {:?}", zh.text);
        assert!(zh.text.contains("中文测试"), "got: {:?}", zh.text);
        assert!(zh.text.contains("Hello PDF"), "got: {:?}", zh.text);
        assert!(!zh.truncated);

        // Scanned PDF with no text preserves legacy page-marker output without error
        let scan = reader
            .extract(&scanned_pdf_fixture(), &call())
            .await
            .unwrap();
        assert!(scan.text.contains("[1]"), "got: {:?}", scan.text);

        // 2. Corrupted file returns named pdf_invalid error
        let corrupt = reader
            .extract(b"%PDF-1.4\nnot-a-valid-pdf-stream", &call())
            .await;
        assert!(
            matches!(
                corrupt,
                Err(CoreError::Legacy {
                    status: 400,
                    code: Some("pdf_invalid"),
                    ..
                })
            ),
            "expected pdf_invalid, got {corrupt:?}"
        );

        // 3. Malicious huge /Columns PDF must not crash or hang Core
        let huge_cols = reader
            .extract(&malicious_huge_columns_pdf_fixture(), &call())
            .await;
        match huge_cols {
            Ok(out) => assert!(
                out.text.len() <= 64,
                "unexpected large output: {}",
                out.text.len()
            ),
            Err(CoreError::Legacy {
                code: Some(code), ..
            }) => assert!(code.starts_with("pdf_"), "unexpected code: {code}"),
            Err(other) => panic!("expected named pdf_* error or bounded output, got {other:?}"),
        }
        assert_eq!(reader.available_slots(), 1);

        // Worker remains completely healthy for subsequent valid reads
        let after = reader
            .extract(&chinese_pdf_fixture("After Malicious"), &call())
            .await
            .unwrap();
        assert!(after.text.contains("中文测试"));
        assert!(after.text.contains("After Malicious"));

        // 4. Hanging script is killed and reaped on timeout without affecting Core
        let hang_path =
            std::env::temp_dir().join(format!("nexbot-pdf-hang-{}.mjs", Uuid::new_v4()));
        std::fs::write(&hang_path, "setTimeout(() => {}, 60000);\n").unwrap();
        let hang_reader = super::super::runtime::PdfReader::with_timeout(
            node,
            hang_path.clone(),
            reaper.clone(),
            Duration::from_millis(300),
        );
        let started = tokio::time::Instant::now();
        let timed_out = hang_reader.extract(b"%PDF-1.4\n", &call()).await;
        let _ = std::fs::remove_file(&hang_path);
        assert!(
            matches!(
                timed_out,
                Err(CoreError::Legacy {
                    status: 504,
                    code: Some("pdf_timeout"),
                    ..
                })
            ),
            "expected pdf_timeout, got {timed_out:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(hang_reader.available_slots(), 1);
        assert_eq!(reaper.quarantined(), 0);
        reaper.shutdown().await;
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
            let reaper = Reaper::new().unwrap();
            let pdf = Arc::new(super::super::runtime::PdfReader::new(
                test_node(),
                test_pdf_script(),
                reaper.clone(),
            ));
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files: files.clone(),
                pdf: Some(pdf),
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

            let pdf_bytes = chinese_pdf_fixture("PDF secret=fixture-att-secret ok");
            let pdf_up = upload(
                &json!({"botId": "b1", "name": "note.pdf", "data": STANDARD.encode(&pdf_bytes)}),
                &cipher,
            )
            .unwrap();
            let pdf_id = pdf_up.file.id.clone();

            let bad_pdf_up = upload(
                &json!({"botId": "b1", "name": "broken.pdf", "data": STANDARD.encode(b"%PDF-1.4\nbroken")}),
                &cipher,
            )
            .unwrap();
            let bad_pdf_id = bad_pdf_up.file.id.clone();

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
            tx.save_attachment(bad_pdf_up, "sess-1", 0, None).await.unwrap();
            tx.save_attachment(unbound, "sess-1", 0, None).await.unwrap();
            let mid = tx
                .publish_chat(core_store::domains::conversations::Publication {
                    bot: "b1",
                    role: "user",
                    kind: "message",
                    content: &format!("[doc.txt](/api/attachments/{fid}) [note.pdf](/api/attachments/{pdf_id}) [broken.pdf](/api/attachments/{bad_pdf_id})"),
                    source: "msg-att-1",
                    task: Some("t1"),
                    conversation: Some("c1"),
                    sender: None,
                })
                .await
                .unwrap();
            tx.bind_attachments(&[fid.clone(), pdf_id.clone(), bad_pdf_id.clone()], "b1", "sess-1", &mid)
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
                allowed_private_model_hosts: vec![],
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
            assert!(pdf_text.contains("中文测试"));
            assert!(pdf_text.contains("PDF"));
            assert!(!pdf_text.contains("fixture-att-secret"));

            let bad_pdf_op = Operation {
                call_id: "call-bad-pdf".into(),
                task: "t1".into(),
                action: "attachment.read".into(),
                args: json!({"action": "attachment.read", "attachmentId": bad_pdf_id})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "a".repeat(64),
                target: "b1".into(),
                version: 1,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg.outbound(&ws, &mut tx, &bad_pdf_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed pdf delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(res.result["code"], "pdf_invalid");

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
            reaper.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn attachment_read_enforces_d27_memory_scope_and_records_evidence() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [17u8; 32];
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
                files,
                pdf: None,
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
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status) VALUES
                     (app.current_wid(),'b1','personal','local-owner','Helper1','active'),
                     (app.current_wid(),'b2','personal','local-owner','Helper2','active');
                 INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version) VALUES
                     (app.current_wid(),'b1','personal','local-owner','{\"inheritDefaults\":true}','ask',1),
                     (app.current_wid(),'b2','personal','local-owner','{\"inheritDefaults\":true}','ask',1);
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                     (app.current_wid(),'c-priv','b1','local-owner','personal','Private','open',1),
                     (app.current_wid(),'c-chan','b1','local-owner','personal','Feishu','open',1),
                     (app.current_wid(),'c-b2','b2','local-owner','personal','Other','open',1);
                 INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES
                     (app.current_wid(),'c-chan','b1','private','{\"channel\":\"feishu\"}',1);
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                     (app.current_wid(),'t-priv','b1','local-owner','c-priv','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-chan','b1','local-owner','c-chan','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-b2','b2','local-owner','c-b2','running',1,1,9999999999999,'sess-1');
                 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                     (app.current_wid(),'t-priv','b1','owner','k-priv'),
                     (app.current_wid(),'t-chan','b1','owner','k-chan'),
                     (app.current_wid(),'t-b2','b2','owner','k-b2');",
            )
            .await;

            let mem_up = upload(
                &json!({"botId": "b1", "name": "private-mem.txt", "data": STANDARD.encode("private memory attachment body")}),
                &cipher,
            )
            .unwrap();
            let mem_id = mem_up.file.id.clone();

            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.save_attachment(mem_up, "memory:doc-priv", 0, None)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
                     VALUES(app.current_wid(),'doc-priv','personal','local-owner','bot','b1','私密记忆','memory/doc-priv',repeat('a',64),'{{}}','active',1,1,'L3');
                     INSERT INTO app.memory_content(wid,document_id,content)
                     VALUES(app.current_wid(),'doc-priv','附件 /api/attachments/{mem_id}');"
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
                vault,
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            let make_op = |call_id: &str, task: &str, target: &str| Operation {
                call_id: call_id.into(),
                task: task.into(),
                action: "attachment.read".into(),
                args: json!({"action": "attachment.read", "attachmentId": mem_id})
                    .as_object()
                    .cloned()
                    .unwrap(),
                hash: "b".repeat(64),
                target: target.into(),
                version: 1,
            };

            // 1. Private owner task on owning bot succeeds and records D27 evidence.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-priv", "t-priv", "b1"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected delivered");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(res.result["text"], "private memory attachment body");
            let recorded: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.assistant_memory_uses WHERE wid=$1 AND task_id='t-priv' AND message_id='document:doc-priv')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(recorded);

            // 2. Channel task on b1 is denied L3 private memory attachment.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-chan", "t-chan", "b1"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed channel delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);

            // 3. Cross-bot task on b2 is denied b1's bot-private memory attachment.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let send = reg
                .outbound(&ws, &mut tx, &make_op("call-b2", "t-b2", "b2"))
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = send(call()).await.unwrap() else {
                panic!("expected failed cross-bot delivery");
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
        })
        .await;
    }

    #[tokio::test]
    async fn format_file_handles_png_gif_video_unsupported_image_and_secret_taint() {
        let mut masks = core_domain::domains::vault::Masks::default();
        masks.include_injected("att-img-secret-99");

        let make_row = |name: &str, mime: &str, size: i64| files::Record {
            file: core_wire::domains::attachments::File {
                id: "att-test".into(),
                bot_id: "b1".into(),
                name: name.into(),
                mime: mime.into(),
                size,
            },
            session: "sess-1".into(),
            message: Some("m-1".into()),
        };

        // 1. Clean PNG (> 512 KiB) returns sniffed image/png + base64 for D08 extraction.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.resize(600 * 1024, 0x22);
        let res = format_file(
            &make_row("big.png", "image/png", png.len() as i64),
            png.clone(),
            &masks,
            None,
            &call(),
        )
        .await
        .unwrap();
        assert_eq!(res["mime"], "image/png");
        assert_eq!(res["size"], png.len());
        assert_eq!(res["images"].as_array().unwrap().len(), 1);
        assert_eq!(res["images"][0]["mimeType"], "image/png");
        assert_eq!(res["images"][0]["data"], STANDARD.encode(&png));

        // 2. Secret-tainted PNG drops the image whole.
        let mut tainted = b"\x89PNG\r\n\x1a\n".to_vec();
        tainted.extend_from_slice(b"att-img-secret-99");
        let res = format_file(
            &make_row("tainted.png", "image/png", tainted.len() as i64),
            tainted,
            &masks,
            None,
            &call(),
        )
        .await
        .unwrap();
        assert!(res["images"].as_array().unwrap().is_empty());

        // 3. GIF returns metadata note without images.
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
        let res = format_file(
            &make_row("anim.gif", "image/gif", gif.len() as i64),
            gif,
            &masks,
            None,
            &call(),
        )
        .await
        .unwrap();
        assert_eq!(res["mime"], "image/gif");
        assert!(res.get("images").is_none());

        // 4. Sniffed MP4 video never emits images even if declared as image/png.
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
        let res = format_file(
            &make_row("clip.mp4", "image/png", mp4.len() as i64),
            mp4,
            &masks,
            None,
            &call(),
        )
        .await
        .unwrap();
        assert_eq!(res["mime"], "video/mp4");
        assert!(res.get("images").is_none());

        // 5. Unsupported image format (SVG) returns error metadata without images.
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'></svg>".to_vec();
        let res = format_file(
            &make_row("icon.svg", "image/svg+xml", svg.len() as i64),
            svg,
            &masks,
            None,
            &call(),
        )
        .await
        .unwrap();
        assert!(res.get("images").is_none());
        assert!(res["error"].as_str().is_some());
    }
}
