use super::*;
use core_store::postgres::{PgStore, fixture::Database};

fn app(wid: Uuid, store: PgStore, m: &Memory) -> AppState {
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
        cipher: WorkspaceCipher::from_root(&[42; 32], None).unwrap(),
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
fn old() -> Value {
    // Generated from parseNexKbArgs and handleKb on origin/dev a71917ef.
    serde_json::from_str(include_str!("../../../../../fixtures/D26/kb-expected.json")).unwrap()
}

#[tokio::test]
async fn legacy_wire_names_usage_and_read_commands() {
    isolated(|db| async move {
        let (state, _, ctx, fence) = setup(&db).await;
        for v in array(&old()["examples"]) {
            let name = format!("kb.{}", string(&v[0]));
            let args = json!({});
            let req = command(&name, &name, &args);
            let result = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
            assert_eq!(result, v[2], "{name}")
        }
        let book = json!({"title":"合成书","slug":"demo","body":"目录"});
        let new = command("kb.create-book", "new", &book);
        assert!(Commands.preview(&state, &ctx, new).await.is_err());
        let created = Commands.execute(&state, &ctx, &fence, new).await.unwrap();
        assert_eq!(created["text"], "已创建知识库「合成书」 (demo)");
        assert_eq!(Commands.replay(&state, &ctx, new).await.unwrap(), created);
        let add = json!({"title":"示例","slug":"test","book":"demo","body":"正文 [[index]]"});
        let created = Commands
            .execute(&state, &ctx, &fence, command("kb.add", "add", &add))
            .await
            .unwrap();
        assert_eq!(created["data"]["page"]["version"], 1);
        let page = json!({"book":"demo","page":"test"});
        let read = Commands
            .execute(&state, &ctx, &fence, command("kb.read", "read", &page))
            .await
            .unwrap();
        assert_eq!(read["data"]["page"]["content"], "正文 [[index]]");
        for alias in ["kb.get", "kb.show"] {
            assert_eq!(
                Commands
                    .execute(&state, &ctx, &fence, command(alias, alias, &page))
                    .await
                    .unwrap(),
                read
            );
            assert_eq!(
                Commands
                    .replay(&state, &ctx, command("kb.read", alias, &page))
                    .await
                    .unwrap(),
                read
            );
        }
        let args = json!({"book":"demo"});
        let toc = Commands
            .execute(&state, &ctx, &fence, command("kb.toc", "toc", &args))
            .await
            .unwrap();
        assert_eq!(toc["data"]["toc"]["pagesTotal"], 2);
        for alias in ["kb.link", "kb.links"] {
            let links = Commands
                .execute(&state, &ctx, &fence, command(alias, alias, &args))
                .await
                .unwrap();
            assert_eq!(links["data"], toc["data"]);
            assert!(string(&links["text"]).contains("互链体检：共 2 页"));
        }
        let input = json!({"query":"合成书"});
        let list = Commands
            .execute(&state, &ctx, &fence, command("kb.list", "list", &input))
            .await
            .unwrap();
        assert_eq!(list["data"]["total"], 1);
        let search_args = json!({"query":"正文","limit":"1"});
        let req = command("kb.search", "search", &search_args);
        let search = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
        assert_eq!(search["data"]["hits"][0]["pageSlug"], "test");
        assert_eq!(Commands.replay(&state, &ctx, req).await.unwrap(), search);
        let del = command("kb.rm", "rm", &page);
        let preview = Commands.preview(&state, &ctx, del).await.unwrap();
        assert_eq!(preview.id, created["data"]["page"]["id"]);
        assert_eq!(preview.summary, "删除知识库页面「示例」");
        assert_eq!(
            preview.detail,
            "将删除知识库「合成书」中的页面「示例」（v1，12 字符）并清理检索索引。"
        );
        let result = Commands
            .execute(&state, &ctx, &fence, approved(del, &preview))
            .await
            .unwrap();
        assert_eq!(result, old()["approved"]);
        assert_eq!(
            Commands.replay(&state, &ctx, req).await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            Commands.replay(&state, &ctx, del).await,
            Err(CoreError::Forbidden)
        );
        let whole = command("kb.delete", "whole", &args);
        let preview = Commands.preview(&state, &ctx, whole).await.unwrap();
        assert_eq!(preview.id, created["data"]["book"]["id"]);
        assert_eq!(preview.summary, "删除知识库「合成书」");
        let result = Commands
            .execute(&state, &ctx, &fence, approved(whole, &preview))
            .await
            .unwrap();
        assert_eq!(result["text"], "已删除知识库「合成书」（含 1 页）");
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
        assert_eq!(a["ok"], true);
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
        assert_eq!(update["data"]["page"]["version"], 2);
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
        let book_id = &created["data"]["book"]["id"];
        let target = json!({"book":"demo","page":"index","approved":true,"id":book_id,"version":1});
        let req = command("kb.delete", "remove", &target);
        let preview = Commands.preview(&state, &ctx, req).await.unwrap();
        assert_ne!(preview.id, *book_id);
        let denied = Commands.execute(&state, &ctx, &fence, req).await.unwrap();
        assert_eq!(denied["ok"], false);
        let swapped = CommandRequest {
            approved: Some(Approval {
                id: string(book_id),
                version: 1,
            }),
            ..req
        };
        assert_eq!(
            Commands
                .execute(&state, &ctx, &fence, swapped)
                .await
                .unwrap()["ok"],
            false
        );
        let stale_version = CommandRequest {
            approved: Some(Approval {
                id: &preview.id,
                version: 2,
            }),
            ..req
        };
        assert_eq!(
            Commands
                .execute(&state, &ctx, &fence, stale_version)
                .await
                .unwrap()["ok"],
            false
        );
        let stale = json!({"book":"demo","page":"index","version":"3"});
        assert!(
            Commands
                .preview(&state, &ctx, command("kb.delete", "stale", &stale))
                .await
                .is_err()
        );
        m.0.lock().unwrap()[0].1.id = "replacement".into();
        assert_eq!(
            Commands
                .execute(&state, &ctx, &fence, approved(req, &preview))
                .await
                .unwrap()["ok"],
            false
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
        tx.library_lock().await.unwrap();
        tx.library_cache_pages(&book,std::slice::from_ref(&page)).await.unwrap();
        tx.commit().await.unwrap();
        m.0.lock().unwrap().push(("private".into(),page));
        let args=json!({"book":"private","title":"新","content":"新正文","page":"index"});
        let req=command("kb.read","read",&args);
        assert_eq!(Commands.execute(&state,&ctx,&fence,req).await.unwrap()["data"]["page"]["content"],"合成材料");
        let del=command("kb.delete","delete",&args);
        assert!(Commands.preview(&state,&ctx,del).await.is_err());
        for op in ["kb.update","kb.create","kb.delete"]{
            let request=CommandRequest{approved:Some(Approval{id:"doc",version:1}),..command(op,op,&args)};
            let result=Commands.execute(&state,&ctx,&fence,request).await.unwrap();
            assert_eq!(result["ok"],false,"{result}");
        }
        let intent=json!({"scope":"bot","title":"测试","book":"new","content":"新正文"});
        for op in ["kb.create-book","kb.create","kb.update"]{
            let result=Commands.execute(&state,&ctx,&fence,command(op,op,&intent)).await.unwrap();
            assert_eq!(result["ok"],false,"{result}");
        }
        assert_eq!(m.0.lock().unwrap().len(),1);
        assert_eq!(m.0.lock().unwrap()[0].1.content,"合成材料");
    }).await
}

#[tokio::test]
async fn duplicate_search_and_replay_never_rerun_the_embedder() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = setup(&db).await;
        let args = json!({"query":"未命中"});
        let request = command("kb.search", "duplicate", &args);
        let (first, second) = tokio::join!(
            Commands.execute(&state, &ctx, &fence, request),
            Commands.execute(&state, &ctx, &fence, request)
        );
        let first = first.unwrap();
        assert_eq!(first["ok"], true);
        assert_eq!(first, second.unwrap());
        assert_eq!(first, Commands.replay(&state, &ctx, request).await.unwrap());
        assert_eq!(m.2.load(Ordering::SeqCst), 1)
    })
    .await;
}
