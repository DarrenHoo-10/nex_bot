use super::*;
use core_store::postgres::{PgStore, fixture::Database};

pub(super) fn app(wid: Uuid, store: PgStore, m: &Memory) -> AppState {
    AppState::new(
        CancellationToken::new(),
        Config {
            core_id: "test".into(),
            now: SystemTime::now,
        },
        store,
        Arc::new(Auth(wid)),
    )
    .with_service(Services {
        reader: Box::new(m.clone()),
        memory: Box::new(m.clone()),
        cipher: WorkspaceCipher::from_root(&[42; 32], None).unwrap().into(),
        retrieval: Box::new(m.clone()),
        reminders: Box::new(m.clone()),
        publisher: Box::new(m.clone()),
    })
}
async fn setup(db: &Database) -> (AppState, Memory, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let ctx = trusted(db.wid, "CLI", "/kb").await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let m = Memory::default();
    (app(db.wid, store, &m), m, ctx, fence)
}
async fn counts(db: &Database) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM app.inbound_receipt WHERE wid=$1 AND source='d24-fixture'),
                (SELECT count(*) FROM app.library_command_receipts WHERE wid=$1),
                (SELECT count(*) FROM app.library_command_results WHERE wid=$1)",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap()
}
fn old() -> Value {
    // Generated from parseNexKbArgs and handleKb on origin/dev a71917ef.
    serde_json::from_str(include_str!("../../../../../fixtures/D26/kb-expected.json")).unwrap()
}

#[tokio::test]
async fn legacy_wire_names_usage_and_read_commands() {
    isolated(|db| async move {
        let (state, memory, ctx, fence) = setup(&db).await;
        for v in array(&old()["examples"]) {
            let name = format!("kb.{}", string(&v[0]));
            let args = json!({});
            let req = command(&name, &name, &args);
            let result = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
            assert_eq!(json!(result), v[2], "{name}")
        }
        let book = json!({"title":"合成书","slug":"demo","body":"目录"});
        let new = command("kb.create-book", "new", &book);
        assert!(Commands.preview(&state, &ctx, new).await.is_err());
        let created = Commands.execute(&state, &ctx, &fence, new).await.unwrap();
        assert_eq!(
            created.text.as_deref().unwrap(),
            "已创建知识库「合成书」 (demo)"
        );
        assert_eq!(Commands.replay(&state, &ctx, new).await.unwrap(), created);
        let add = json!({"title":"示例","slug":"test","book":"demo","body":"正文 [[index]]"});
        let created = Commands
            .execute(&state, &ctx, &fence, command("kb.add", "add", &add))
            .await
            .unwrap();
        assert_eq!(created.data["page"]["version"], 1);
        let shadow = db.shadow_store().await;
        assert!(matches!(
            ctx.claim(&shadow, &call()).await,
            Err(CoreError::Forbidden)
        ));
        let reader = app(db.wid, shadow, &memory);
        let page = json!({"book":"demo","page":"test"});
        let read = Commands
            .execute(&reader, &ctx, None, command("kb.read", "read", &page))
            .await
            .unwrap();
        assert_eq!(read.data["page"]["content"], "正文 [[index]]");
        for alias in ["kb.get", "kb.show"] {
            assert_eq!(
                Commands
                    .execute(&reader, &ctx, None, command(alias, alias, &page))
                    .await
                    .unwrap(),
                read
            );
            assert_eq!(
                Commands
                    .replay(&reader, &ctx, command("kb.read", alias, &page))
                    .await
                    .unwrap(),
                read
            );
        }
        let args = json!({"book":"demo"});
        let toc = Commands
            .execute(&reader, &ctx, None, command("kb.toc", "toc", &args))
            .await
            .unwrap();
        assert_eq!(toc.data["toc"]["pagesTotal"], 2);
        for alias in ["kb.link", "kb.links"] {
            let links = Commands
                .execute(&reader, &ctx, None, command(alias, alias, &args))
                .await
                .unwrap();
            assert_eq!(links.data, toc.data);
            assert!(links.text.as_deref().unwrap().contains("互链体检：共 2 页"));
        }
        let input = json!({"query":"合成书"});
        let list = Commands
            .execute(&reader, &ctx, None, command("kb.list", "list", &input))
            .await
            .unwrap();
        assert_eq!(list.data["total"], 1);
        let search_args = json!({"query":"正文","limit":"1"});
        let req = command("kb.search", "search", &search_args);
        let search = Commands.execute(&reader, &ctx, None, req).await.unwrap();
        assert_eq!(search.data["hits"][0]["pageSlug"], "test");
        assert_eq!(Commands.replay(&reader, &ctx, req).await.unwrap(), search);
        assert_eq!(counts(&db).await, (2, 2, 2));
        let del = command("kb.rm", "rm", &page);
        let preview = Commands.preview(&reader, &ctx, del).await.unwrap();
        assert_eq!(preview.id, created.data["page"]["id"]);
        assert_eq!(preview.summary, "删除知识库页面「示例」");
        assert_eq!(
            preview.detail,
            "将删除知识库「合成书」中的页面「示例」（v1，12 字符）并清理检索索引。"
        );
        let result = Commands
            .execute(&state, &ctx, &fence, approved(del, &preview))
            .await
            .unwrap();
        assert_eq!(json!(result), old()["approved"]);
        let refreshed = Commands.replay(&reader, &ctx, req).await.unwrap();
        assert_eq!(refreshed.data["hits"], json!([]));
        assert_eq!(
            Commands.replay(&state, &ctx, del).await,
            Err(CoreError::Forbidden)
        );
        let whole = command("kb.delete", "whole", &args);
        let preview = Commands.preview(&reader, &ctx, whole).await.unwrap();
        assert_eq!(preview.id, created.data["book"]["id"]);
        assert_eq!(preview.summary, "删除知识库「合成书」");
        let result = Commands
            .execute(&state, &ctx, &fence, approved(whole, &preview))
            .await
            .unwrap();
        assert_eq!(result.text.unwrap(), "已删除知识库「合成书」（含 1 页）");
    })
    .await;
}

#[tokio::test]
async fn concurrent_receipt_restart_and_revocation() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let book = json!({"title":"演示","slug":"guide"});
        let req = command("kb.create-book", "new", &book);
        assert_eq!(
            Commands.replay(&state, &ctx, req).await,
            Err(CoreError::NotFound)
        );
        let (a, b) = tokio::join!(
            Commands.execute(&state, &ctx, &fence, req),
            Commands.execute(&state, &ctx, &fence, req)
        );
        let a = a.unwrap();
        assert!(a.ok);
        assert_eq!(a, b.unwrap());
        assert_eq!(m.0.lock().unwrap().len(), 1);
        let add = json!({"book":"guide","title":"页","slug":"t","text":"甲"});
        let req = command("kb.create", "new", &add);
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, req).await,
            Err(CoreError::InputMismatch)
        );
        let req = command("kb.create", "create", &add);
        let original = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
        let alias = command("kb.add", "create", &add);
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, alias).await.unwrap(),
            original
        );
        let changed = json!({"book":"guide","title":"页","slug":"t","text":"乙"});
        assert_eq!(
            Commands
                .execute(
                    &state,
                    &ctx,
                    &fence,
                    command("kb.create", "create", &changed)
                )
                .await,
            Err(CoreError::InputMismatch)
        );
        assert_eq!(
            Commands
                .replay(
                    &state,
                    &ctx,
                    CommandRequest {
                        session: "other",
                        ..req
                    }
                )
                .await,
            Err(CoreError::InputMismatch)
        );
        assert_eq!(m.0.lock().unwrap().len(), 2);
        let modify = json!({"book":"guide","page":"t","content":"改过的正文","expectedVersion":1});
        let edit = command("kb.update", "edit", &modify);
        let update = Commands.execute(&state, &ctx, &fence, edit).await.unwrap();
        assert_eq!(update.data["page"]["version"], 2);
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, edit).await.unwrap(),
            update
        );
        assert_eq!(
            Commands.replay(&state, &ctx, req).await,
            Err(CoreError::Forbidden)
        );
        drop(state);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.unwrap();
        let state = app(db.wid, db.fresh_store().await, &m);
        let fence = ctx.claim(state.store().unwrap(), &call()).await.unwrap();
        assert_eq!(Commands.replay(&state, &ctx, edit).await.unwrap(), update);
        {
            let mut pages = m.0.lock().unwrap();
            let p = &mut pages.iter_mut().find(|(_, p)| p.slug == "t").unwrap().1;
            assert_eq!(p.version, 2);
            p.access_level = "revoked".into();
        }
        assert_eq!(
            Commands.replay(&state, &ctx, edit).await,
            Err(CoreError::Forbidden)
        );
        m.0.lock().unwrap().retain(|(_, p)| p.slug != "t");
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, edit).await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(m.0.lock().unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn delete_never_trusts_args_or_rebound_slug() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let new = json!({"title":"书","slug":"demo"});
        let created = Commands
            .execute(
                &state,
                &ctx,
                &fence,
                command("kb.create-book", "book", &new),
            )
            .await
            .unwrap();
        let book_id = &created.data["book"]["id"];
        let target = json!({"book":"demo","page":"index","approved":true,"id":book_id,"version":1});
        let req = command("kb.delete", "remove", &target);
        let preview = Commands.preview(&state, &ctx, req).await.unwrap();
        assert_ne!(preview.id, *book_id);
        let denied = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
        assert!(!denied.ok);
        let swapped = CommandRequest {
            approved: Some(Approval {
                id: string(book_id),
                version: 1,
                snapshot: None,
            }),
            ..req
        };
        assert!(
            !Commands
                .execute(&state, &ctx, &fence, swapped)
                .await
                .unwrap()
                .ok
        );
        let stale_version = CommandRequest {
            approved: Some(Approval {
                id: &preview.id,
                version: 2,
                snapshot: None,
            }),
            ..req
        };
        assert!(
            !Commands
                .execute(&state, &ctx, &fence, stale_version)
                .await
                .unwrap()
                .ok
        );
        let stale = json!({"book":"demo","page":"index","version":"3"});
        assert!(
            Commands
                .preview(&state, &ctx, command("kb.delete", "stale", &stale))
                .await
                .is_err()
        );
        m.0.lock().unwrap()[0].1.id = "replacement".into();
        assert!(
            !Commands
                .execute(&state, &ctx, &fence, approved(req, &preview))
                .await
                .unwrap()
                .ok
        );
        assert_eq!(m.0.lock().unwrap()[0].1.id, "replacement");
    })
    .await;
}
#[tokio::test]
async fn bot_private_targets_are_read_only() {
    isolated(|db|async move {
        let (state,m,ctx,fence)=setup(&db).await;
        db.seed(state.store().unwrap(),&ctx,&fence,
            "INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,index_document_id,status,version,created_at,updated_at)
              VALUES(app.current_wid(),'private','w','local-owner','private','私有','', 'bot','b','doc','active',1,1,1)").await;
        let book=Book{id:"private".into(),scope:"bot".into(),bot_id:Some("b".into()),index_document_id:Some("doc".into()),..Default::default()};
        let page=Page{id:"doc".into(),slug:"index".into(),version:1,content:"合成材料".into(),..Default::default()};
        let mut tx=state.store().unwrap().write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_cache_pages(&book,std::slice::from_ref(&page)).await.unwrap();
        tx.commit().await.unwrap();
        m.0.lock().unwrap().push(("private".into(),page));
        let args=json!({"book":"private","title":"新","content":"新正文","page":"index"});
        let req=command("kb.read","read",&args);
        assert_eq!(Commands.execute(&state,&ctx,&fence,req).await.unwrap().data["page"]["content"],"合成材料");
        let del=command("kb.delete","delete",&args);
        assert!(Commands.preview(&state,&ctx,del).await.is_err());
        for op in ["kb.update","kb.create","kb.delete"]{
            let request=CommandRequest{approved:Some(Approval{id:"doc",version:1,snapshot:None}),..command(op,op,&args)};
            let result=Commands.execute(&state,&ctx,&fence,request).await.unwrap();
            assert!(!result.ok,"{result:?}");
        }
        let intent=json!({"scope":"bot","title":"测试","book":"new","content":"新正文"});
        for op in ["kb.create-book","kb.create","kb.update"]{
            let result=Commands.execute(&state,&ctx,&fence,command(op,op,&intent)).await.unwrap();
            assert!(!result.ok,"{result:?}");
        }
        assert_eq!(m.0.lock().unwrap().len(),1);
        assert_eq!(m.0.lock().unwrap()[0].1.content,"合成材料");
    }).await
}

#[tokio::test]
async fn read_only_resends_query_without_a_writer_or_receipt() {
    isolated(|db| async move {
        let (state, m, ctx, _) = setup(&db).await;
        let args = json!({"query":"未命中"});
        let request = command("kb.search", "", &args);
        let (first, second) = tokio::join!(
            Commands.execute(&state, &ctx, None, request),
            Commands.execute(&state, &ctx, None, request)
        );
        let first = first.unwrap();
        assert!(first.ok);
        assert_eq!(first, second.unwrap());
        assert_eq!(first, Commands.replay(&state, &ctx, request).await.unwrap());
        assert_eq!(m.2.load(Ordering::SeqCst), 3);
        assert_eq!(counts(&db).await, (0, 0, 0));
    })
    .await;
}

#[tokio::test]
async fn candidate_rollback_and_concurrent_retries_use_one_committed_result() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"title":"并发测试","slug":"retry"});
        let req = CommandRequest {
            binding: Binding::Fixture {
                event: Some("stable-command"),
                prior: None,
            },
            ..command("kb.create-book", "first", &args)
        };
        assert_eq!(
            Commands.execute(&state, &ctx, None, req).await,
            Err(CoreError::StaleFence)
        );
        // Fail between the book INSERT and index-page creation. Neither the
        // D24 acceptance nor the book can outlive the aborted transaction.
        m.3.store(true, Ordering::SeqCst);
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, req).await,
            Err(CoreError::Busy)
        );
        assert_eq!(counts(&db).await, (0, 0, 0));
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM app.kb_books WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(books, 0);

        let retry = CommandRequest {
            receipt: "next",
            ..req
        };
        let other = CommandRequest {
            receipt: "other",
            ..req
        };
        let (a, b) = tokio::join!(
            Commands.execute(&state, &ctx, &fence, retry),
            Commands.execute(&state, &ctx, &fence, other),
        );
        let a = a.unwrap();
        assert!(a.ok);
        assert_eq!(b.unwrap(), a);
        assert_eq!(m.0.lock().unwrap().len(), 1);
        assert_eq!(counts(&db).await, (1, 1, 1));
        let recorded: String = sqlx::query_scalar(
            "SELECT receipt_id FROM app.inbound_receipt
             WHERE wid=$1 AND source='d24-fixture' AND event_key='stable-command'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(matches!(recorded.as_str(), "next" | "other"));
        let prior = CommandRequest {
            receipt: &recorded,
            ..req
        };
        assert_eq!(Commands.replay(&state, &ctx, prior).await.unwrap(), a);
        assert_eq!(
            Commands.replay(&state, &ctx, req).await,
            Err(CoreError::NotFound)
        );
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, req).await.unwrap(),
            a
        );
        let different = json!({"title":"其他标题","slug":"retry"});
        let changed = CommandRequest {
            args: &different,
            ..req
        };
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, changed).await,
            Err(CoreError::InputMismatch)
        );
        assert_eq!(counts(&db).await, (1, 1, 1));
    })
    .await;
}

#[tokio::test]
async fn approved_book_requires_locked_page_set_and_kind() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"title":"合成书","slug":"guide"});
        let reply = Commands
            .execute(
                &state,
                &ctx,
                &fence,
                command("kb.create-book", "book", &args),
            )
            .await
            .unwrap();
        let page = json!({"book":"guide","title":"合成页面","slug":"more","content":"正文"});
        Commands
            .execute(&state, &ctx, &fence, command("kb.create", "page", &page))
            .await
            .unwrap();
        let args = json!({"book":"guide","snapshot":"untrusted"});
        let request = command("kb.rm", "remove", &args);
        let preview = Commands.preview(&state, &ctx, request).await.unwrap();
        assert_eq!(preview.id, reply.data["book"]["id"]);
        let snapshot: Value = serde_json::from_str(preview.snapshot.as_deref().unwrap()).unwrap();
        assert_eq!(snapshot["kind"], "book");
        let req = approved(request, &preview);
        for forged in [None, Some(""), Some(r#"{"kind":"page"}"#)] {
            let unconfirmed = CommandRequest {
                approved: Some(Approval {
                    snapshot: forged,
                    ..req.approved.unwrap()
                }),
                ..req
            };
            let denied = Commands
                .execute(&state, &ctx, &fence, unconfirmed)
                .await
                .unwrap();
            assert!(!denied.ok);
        }

        // The read catalog can still be identical while the rows D27
        // actually locked have changed. Never call delete on a mismatch.
        let mut live =
            m.0.lock()
                .unwrap()
                .iter()
                .map(|(_, p)| (p.id.clone(), p.version))
                .collect::<Vec<_>>();
        live.sort_unstable();
        let mut extra = live.clone();
        extra.push(("zz-extra".into(), 1));
        extra.sort_unstable();
        let mut edited = live.clone();
        edited[0].1 += 1;
        for locked in [extra, live[1..].to_vec(), edited] {
            m.6.lock().unwrap().locked_members = Some(locked);
            assert_eq!(
                Commands
                    .execute(&state, &ctx, &fence, req)
                    .await
                    .unwrap()
                    .error
                    .as_deref(),
                Some("审批期间知识库页面清单已变化，已中止删除，请重新发起确认")
            );
            assert_eq!(m.0.lock().unwrap().len(), 2);
            assert_eq!(counts(&db).await, (2, 2, 2));
        }
        m.6.lock().unwrap().locked_members = None;
        m.0.lock().unwrap()[0].1.version += 1;
        assert!(
            !Commands
                .execute(&state, &ctx, &fence, req)
                .await
                .unwrap()
                .ok
        );
        m.0.lock().unwrap()[0].1.version -= 1;
        // Keep the same book version, page count and slugs, but exchange
        // one ID while the delete waits to register its receipt.
        let mut writer=db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.inbound_receipt IN SHARE MODE").execute(&mut *writer).await.unwrap();
        let change = async {
            tokio::time::timeout(std::time::Duration::from_secs(1),async {
                while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND relation='app.inbound_receipt'::regclass AND NOT granted)").fetch_one(&db.admin).await.unwrap() {
                    tokio::task::yield_now().await;
                }
            }).await.expect("waiting on command registration");
            let old = std::mem::replace(&mut m.0.lock().unwrap()[0].1.id, "another-page".into());
            writer.commit().await.unwrap();
            old
        };
        let (result, old) = tokio::join!(Commands.execute(&state, &ctx, &fence, req), change);
        assert_eq!(
            result.unwrap().error.as_deref(),
            Some("审批期间知识库页面清单已变化，已中止删除，请重新发起确认")
        );
        assert_eq!(counts(&db).await, (2, 2, 2));
        {
            let mut pages = m.0.lock().unwrap();
            assert_eq!(pages.len(), 2);
            pages[0].1.id = old;
            pages.reverse();
        }
        let refreshed = Commands.preview(&state, &ctx, request).await.unwrap();
        assert_eq!(preview.snapshot, refreshed.snapshot);
        let deleted = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
        assert_eq!(deleted.data["count"], 2);
        assert!(m.0.lock().unwrap().is_empty());
        assert_eq!(counts(&db).await, (3, 3, 0));
        assert_eq!(
            Commands.execute(&state, &ctx, &fence, req).await,
            Err(CoreError::Forbidden)
        );
    })
    .await;
}

#[tokio::test]
async fn legacy_delete_version_errors_are_public_before_confirmation() {
    // Synthetic version inputs run through origin/dev a71917ef handleKb,
    // with previewDelete returning a workspace page at version 1.
    let samples: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/D26/kb-delete-versions.json"
    ))
    .unwrap();
    isolated(|db| async move {
        let (state, _, ctx, fence) = setup(&db).await;
        let args = json!({"title":"示例","slug":"demo"});
        Commands
            .execute(
                &state,
                &ctx,
                &fence,
                command("kb.create-book", "book", &args),
            )
            .await
            .unwrap();
        for sample in array(&samples) {
            let args = json!({"book":"demo","page":"index","version":sample[0]});
            let result = Commands
                .preview(&state, &ctx, command("kb.delete", "", &args))
                .await;
            match result {
                Ok(p) => {
                    assert!(sample[1].is_null(), "{sample}");
                    assert_eq!(p.version, 1);
                    assert_eq!(p.snapshot, None);
                }
                Err(e) => {
                    let public = e.public();
                    assert_eq!(public.message, sample[1], "{sample}");
                    assert_eq!(
                        public.status,
                        if public.message.starts_with("参数 ") {
                            400
                        } else {
                            409
                        }
                    );
                }
            }
        }
        let args = json!({"book":"missing","version":false});
        let err = Commands
            .preview(&state, &ctx, command("kb.delete", "", &args))
            .await
            .err()
            .unwrap();
        assert_eq!(err.public().message, "参数 version 必须为整数");
        let args = json!({"book":"demo","page":"index","expectedVersion":1,"version":"bad"});
        assert!(
            Commands
                .preview(&state, &ctx, command("kb.delete", "", &args))
                .await
                .is_ok()
        );
        assert_eq!(counts(&db).await, (1, 1, 1));
    })
    .await;
}

#[tokio::test]
async fn prior_replay_releases_writer_and_rolls_back_candidate() {
    isolated(|db| async move {
        let store = db.single_store().await;
        let ctx = trusted(db.wid, "CLI", "/kb").await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let m = Memory::default();
        let state = app(db.wid, store, &m);
        let args = json!({"title":"回放","slug":"replay"});
        let first = command("kb.create-book", "initial", &args);
        let created = Commands.execute(&state, &ctx, &fence, first).await.unwrap();
        let retry = CommandRequest {
            receipt: "candidate",
            binding: Binding::Fixture {
                event: None,
                prior: Some("initial"),
            },
            ..first
        };
        let replayed = Commands.execute(&state, &ctx, &fence, retry).await.unwrap();
        assert!(created.ok);
        assert_eq!(replayed, created);
        assert_eq!(counts(&db).await, (1, 1, 1));
        assert_eq!(m.0.lock().unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn legacy_document_and_chunk_only_recall_without_lexical_or_matter_rows() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"title":"测试书","slug":"sample","body":"第一页"});
        let book = Commands
            .execute(&state, &ctx, &fence, command("kb.create-book", "b", &args))
            .await
            .unwrap();
        let args = json!({"book":"sample","slug":"only","title":"第二页","body":"另一个段落"});
        let page = Commands
            .execute(&state, &ctx, &fence, command("kb.create", "p", &args))
            .await
            .unwrap();
        let store = state.store().unwrap();
        db.seed(store, &ctx, &fence, "DELETE FROM app.library_work")
            .await;
        for (id, body, similarity) in [
            (&book.data["indexPage"]["id"], "第一页", 0.65f32),
            (&page.data["page"]["id"], "另一个段落", 0.91f32),
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            let id = string(id);
            tx.library_invalidate(id, false).await.unwrap();
            let ticket = tx.library_ticket(id).await.unwrap().unwrap();
            let p =
                m.0.lock()
                    .unwrap()
                    .iter()
                    .find(|(_, p)| p.id == id)
                    .unwrap()
                    .1
                    .clone();
            tx.library_finish_index(
                &ticket,
                Some(&p),
                &[work::Line {
                    chunk: 0,
                    line: 0,
                    text: body.into(),
                }],
                &[Vector {
                    model: "demo".into(),
                    values: vec![similarity],
                }],
                1,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        m.4.store(true, Ordering::SeqCst);
        let args = json!({"query":"语义相关"});
        let req = command("kb.search", "", &args);
        let result = Commands.execute(&state, &ctx, None, req).await.unwrap();
        // origin/dev memory-find.ts bestChunkByDocKey fusion on synthetic data.
        let expected: Value =
            serde_json::from_str(include_str!("../../../../../fixtures/D26/recall.json")).unwrap();
        assert_eq!(
            json!(
                array(&result.data["hits"])
                    .iter()
                    .map(|h| &h["pageSlug"])
                    .collect::<Vec<_>>()
            ),
            expected
        );
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.document_chunk_vectors SET line_hash='obsolete'",
        )
        .await;
        let result = Commands.execute(&state, &ctx, None, req).await.unwrap();
        assert_eq!(array(&result.data["hits"]).len(), 1);
        assert_eq!(result.data["hits"][0]["pageSlug"], "index");
        db.seed(
            store,
            &ctx,
            &fence,
            "DELETE FROM app.document_chunks; DELETE FROM app.library_page_catalog",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.library_scan_missing(&m).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(!read.library_needs_scan().await.unwrap());
        let tickets = read.library_due(2).await.unwrap();
        assert_eq!(tickets.len(), 2);
        assert!(tickets.iter().all(|t| t.kind == "backfill"));
    })
    .await
}

#[tokio::test]
async fn opening_a_matter_acknowledges_only_intentional_owner_reads() {
    use crate::http;
    async fn get(app: &axum::Router, path: &str, headers: &[(&str, &str)]) -> Value {
        let mut req = Request::get(path).header("authorization", "owner");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap()
    }
    async fn seen(db: &Database) -> String {
        sqlx::query_scalar("SELECT seen_revision FROM app.library_reading WHERE wid=$1 AND saved")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap()
    }
    isolated(|db|async move{
        let (state,m,ctx,fence)=setup(&db).await;
        let writer=http::router(&[ROUTES],state.clone());
        let (_,item)=send(&writer,"owner","/memory-add",json!({"text":"可查看的事项"})).await;
        let url=format!("/api/memory/library/memory?id={}",string(&item["id"]));
        let (status,_)=send(&writer,"owner","/memory-save",json!({"id":item["id"],"saved":true})).await;
        assert_eq!(status,200);
        db.seed(state.store().unwrap(),&ctx,&fence,
            "UPDATE app.library_settings SET initialized=true; UPDATE app.library_reading SET seen_revision='older'").await;
        let shadow=http::router(&[ROUTES],app(db.wid,db.shadow_store().await,&m));
        let detail=get(&shadow,&url,&[]).await;
        assert_eq!(seen(&db).await,"older");
        for headers in [
            vec![("purpose","Prefetch")],
            vec![("sec-purpose","prefetch;prerender")],
            vec![("sec-fetch-site","cross-site")],
        ]{
            assert_eq!(get(&writer,&url,&headers).await,detail);
            assert_eq!(seen(&db).await,"older");
        }
        let mut blocked=db.admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM app.library_reading WHERE wid=$1 FOR UPDATE")
            .bind(db.wid).execute(&mut *blocked).await.unwrap();
        assert_eq!(get(&writer,&url,&[]).await,detail);
        blocked.rollback().await.unwrap();
        assert_eq!(seen(&db).await,"older");
        assert_eq!(get(&writer,&url,&[]).await,detail);
        let revision=seen(&db).await;
        assert_ne!(revision,"older");
        assert_eq!(get(&writer,&url,&[]).await,detail);
        assert_eq!(seen(&db).await,revision);
    }).await
}

#[tokio::test]
async fn offline_embedding_does_not_block_catalog_or_shadow_reads() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"title":"示例书","slug":"demo","body":"正文"});
        let created = Commands
            .execute(&state, &ctx, &fence, command("kb.create-book", "b", &args))
            .await
            .unwrap();
        let id = string(&created.data["indexPage"]["id"]);
        let store = state.store().unwrap();
        db.seed(
            store,
            &ctx,
            &fence,
            "DELETE FROM app.library_page_catalog; DELETE FROM app.document_chunks",
        )
        .await;
        let shadow = app(db.wid, db.shadow_store().await, &m);
        let args = json!({"book":"demo"});
        let req = command("kb.toc", "", &args);
        assert!(Commands.execute(&shadow, &ctx, None, req).await.unwrap().ok);
        let count = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.library_page_catalog")
                .fetch_one(&db.admin)
        };
        assert_eq!(count().await.unwrap(), 0);
        m.5.store(true, Ordering::SeqCst);
        let svc = state.service::<Services>().unwrap();
        assert!(matches!(
            worker::sync_page(&state, &svc, &ctx, &fence, id).await,
            Err(CoreError::Timeout)
        ));
        assert_eq!(count().await.unwrap(), 1);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_ticket(id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(Commands.replay(&shadow, &ctx, req).await.unwrap().ok);
    })
    .await
}

#[tokio::test]
async fn embedding_registration_exhaustion_recomputes_after_backoff_without_owner_action() {
    isolated(|db| async move {
        let (state,m,ctx,fence)=setup(&db).await;
        let args=json!({"title":"一次","slug":"first","body":"合成测试"});
        let created=Commands.execute(&state,&ctx,&fence,command("kb.create-book","first",&args)).await.unwrap();
        let id=string(&created.data["indexPage"]["id"]);
        let store=state.store().unwrap();
        let svc=state.service::<Services>().unwrap();
        m.4.store(true,Ordering::SeqCst);
        sqlx::raw_sql("CREATE SEQUENCE app.busy_calls;
          CREATE FUNCTION app.fixture_busy_index() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
          BEGIN
            IF nextval('app.busy_calls')<=6 THEN RAISE EXCEPTION 'busy' USING ERRCODE='55P03'; END IF;
            RETURN NEW;
          END $$;
          CREATE TRIGGER fixture_busy BEFORE INSERT ON app.matter_vectors FOR EACH ROW EXECUTE FUNCTION app.fixture_busy_index();")
            .execute(&db.admin).await.unwrap();
        let old=store.read(&ctx).await.unwrap().library_ticket(id).await.unwrap().unwrap();
        let key=hash(&json!(["library.index", old.kind,old.id,old.token,old.step]).to_string());
        assert_eq!(worker::sync_page(&state,&svc,&ctx,&fence,id).await,Err(CoreError::Busy));
        assert_eq!(m.2.load(Ordering::SeqCst),1);
        let counters=||sqlx::query_as::<_,(i64,i64,i64)>("SELECT
            (SELECT count(*) FROM app.inbound_receipt WHERE source='library.index'),
            (SELECT count(*) FROM app.library_work),
            (SELECT count(*) FROM app.library_closed WHERE kind='index')").fetch_one(&db.admin);
        assert_eq!(counters().await.unwrap(),(0,1,0));
        let calls:i64=sqlx::query_scalar("SELECT last_value FROM app.busy_calls").fetch_one(&db.admin).await.unwrap();
        assert_eq!(calls,4);
        let due:i64=sqlx::query_scalar("SELECT due_at FROM app.library_work").fetch_one(&db.admin).await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert!(read.library_due(due-1).await.unwrap().is_empty());
        assert_eq!(read.library_due(due).await.unwrap().len(),1);
        drop(read);
        let restarted=app(db.wid,store.clone(),&m);
        let writer=crate::http::router(&[ROUTES],restarted.clone());
        assert_eq!(send(&writer,"owner","/unknown",Value::Null).await.1["items"],json!([]));
        assert_eq!(send(&writer,"owner","/close-unknown",json!({"key":key,"confirmed":true})).await.0,404);
        db.seed(store,&ctx,&fence,"UPDATE app.library_work SET due_at=0").await;
        worker::sync_page(&restarted,&svc,&ctx,&fence,id).await.unwrap();
        // Two more busy registrations and then success, using the same
        // recalculated vector batch in process.
        assert_eq!(m.2.load(Ordering::SeqCst),2);
        assert_eq!(counters().await.unwrap(),(1,0,0));
        let lines=[work::Line{chunk:-1,line:0,text:"合成测试".into()}];
        let vectors=[Vector{model:"m".into(),values:vec![1.0]}];
        let late=core_store::domains::library::EmbeddingResult::new(&old,&lines,&vectors,1,true).unwrap();
        assert_eq!(store.register_result(&ctx,&fence,&late).await,Err(CoreError::Conflict));
    }).await
}

#[tokio::test]
async fn overlapping_embedding_and_interrupted_process_leave_no_persistent_slot() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"title":"工作票","slug":"first","body":"样本"});
        let created = Commands
            .execute(
                &state,
                &ctx,
                &fence,
                command("kb.create-book", "first", &args),
            )
            .await
            .unwrap();
        let id = string(&created.data["indexPage"]["id"]);
        let svc = state.service::<Services>().unwrap();
        let store = state.store().unwrap();
        m.4.store(true, Ordering::SeqCst);
        let started = Arc::new(tokio::sync::Notify::new());
        m.6.lock().unwrap().embed_gate =
            Some((started.clone(), Arc::new(tokio::sync::Notify::new())));
        {
            let first = worker::sync_page(&state, &svc, &ctx, &fence, id);
            tokio::pin!(first);
            tokio::select! {
                result=&mut first=>panic!("provider should still be in flight: {result:?}"),
                _=started.notified()=>{}
            }
            worker::sync_page(&state, &svc, &ctx, &fence, id)
                .await
                .unwrap();
            assert_eq!(m.2.load(Ordering::SeqCst), 1);
        }
        let restarted = app(db.wid, store.clone(), &m);
        let svc = restarted.service::<Services>().unwrap();
        worker::sync_page(&restarted, &svc, &ctx, &fence, id)
            .await
            .unwrap();
        assert_eq!(m.2.load(Ordering::SeqCst), 2);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_ticket(id)
                .await
                .unwrap()
                .is_none()
        );
    })
    .await;
}

#[tokio::test]
async fn embedding_batches_resume_only_missing_lines_and_back_off_across_failures() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let body = (0..76)
            .map(|n| format!("合成内容第{n}行"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let args = json!({"title":"多批","slug":"batches","body":body});
        let created = Commands
            .execute(
                &state,
                &ctx,
                &fence,
                command("kb.create-book", "create", &args),
            )
            .await
            .unwrap();
        let id = string(&created.data["indexPage"]["id"]);
        let store = state.store().unwrap();
        let svc = state.service::<Services>().unwrap();
        let cancelled = app(db.wid, store.clone(), &m);
        cancelled.shutdown.cancel();
        worker::sync_page(&cancelled, &svc, &ctx, &fence, id)
            .await
            .unwrap();
        assert_eq!(m.2.load(Ordering::SeqCst), 0);
        worker::sync_page(&state, &svc, &ctx, &fence, id)
            .await
            .unwrap();
        let pending: (bool, i64, i64) =
            sqlx::query_as("SELECT due_at>0,failures,step FROM app.library_work")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(pending, (true, 1, 1));
        worker::sync_page(&state, &svc, &ctx, &fence, id)
            .await
            .unwrap();
        assert_eq!(m.2.load(Ordering::SeqCst), 1);
        let first: i64 = sqlx::query_scalar("SELECT due_at FROM app.library_work")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        db.seed(store, &ctx, &fence, "UPDATE app.library_work SET due_at=0")
            .await;
        m.5.store(true, Ordering::SeqCst);
        assert_eq!(
            worker::sync_page(&state, &svc, &ctx, &fence, id).await,
            Err(CoreError::Timeout)
        );
        let next: i64 = sqlx::query_scalar("SELECT due_at FROM app.library_work WHERE failures=2")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert!(next >= first + 1000);
        m.5.store(false, Ordering::SeqCst);
        db.seed(store, &ctx, &fence, "UPDATE app.library_work SET due_at=0")
            .await;
        m.4.store(true, Ordering::SeqCst);
        worker::sync_page(&state, &svc, &ctx, &fence, id)
            .await
            .unwrap();
        let receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.inbound_receipt WHERE source='library.index'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(receipts >= 2);
        assert_eq!(m.2.load(Ordering::SeqCst) as i64, receipts + 2);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_ticket(id)
                .await
                .unwrap()
                .is_none()
        );
    })
    .await
}

// Public D01 method/path pairs from legacy-public.tsv c2fd00f8f.
// Exercise the domain owner check for each pair using an authenticated
// non-owner. A missing route, unsupported method or uninstalled dependency
// cannot pass as an authorization decision.
#[tokio::test]
async fn legacy_library_routes_reach_the_owner_check() {
    async fn scenario(db: Database) {
        let (state, _, _, _) = setup(&db).await;
        let router = crate::router(state);
        for (method, route) in [
            ("GET", ""),
            ("GET", "/"),
            ("GET", "/book"),
            ("GET", "/collected"),
            ("POST", "/create-book"),
            ("POST", "/create-page"),
            ("POST", "/delete"),
            ("POST", "/delete-memory"),
            ("GET", "/memories"),
            ("GET", "/memory"),
            ("POST", "/memory-add"),
            ("POST", "/memory-delete"),
            ("POST", "/memory-done"),
            ("POST", "/memory-fix"),
            ("POST", "/memory-move"),
            ("POST", "/memory-save"),
            ("POST", "/options"),
            ("POST", "/project-delete"),
            ("POST", "/project-merge"),
            ("POST", "/project-unmerge"),
            ("POST", "/project-update"),
            ("POST", "/reading-state"),
            ("GET", "/reminders"),
            ("POST", "/reminders"),
            ("POST", "/search"),
            ("GET", "/shares"),
            ("POST", "/shares"),
            ("GET", "/shelf"),
            ("POST", "/sources"),
            ("GET", "/toc"),
            ("POST", "/update-book"),
            ("POST", "/update-page"),
        ] {
            let body = if method == "GET" {
                Value::Null
            } else {
                json!({})
            };
            let (status, result) = send(&router, "member", route, body).await;
            assert_eq!(status, 403, "{method} {route}: {result}");
            assert!(
                result.to_string().contains("此账号没有查看知识库的权限"),
                "{method} {route}: {result}"
            );
        }
    }
    isolated(scenario).await;
}
