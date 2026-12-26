use super::*;
use core_store::postgres::fixture::Database;

const PUBLIC_TITLE: &str = "可见性试验";
// Retain the original D27 headers in the adapter deliberately, as if a
// cached snapshot overlapped withdrawal. None of the views may disclose it.
async fn views(state: &AppState, ctx: &WorkspaceContext, visible: bool) {
    let router = http::router(&[ROUTES], state.clone());
    for (path, needle) in [
        ("/shelf", PUBLIC_TITLE),
        ("", "合成撤回正文"),
        ("/memories", "合成撤回摘要"),
    ] {
        let (code, value) = send(&router, "owner", path, Value::Null).await;
        assert_eq!(code, 200, "{path} {value}");
        assert_eq!(
            value.to_string().contains(needle),
            visible,
            "{path} {value}"
        );
    }
    let search = json!({"query":"合成撤回正文"});
    let hits = Commands
        .execute(state, ctx, None, command("kb.search", "search", &search))
        .await
        .unwrap();
    assert!(hits.ok);
    assert_eq!(!array(&hits.data["hits"]).is_empty(), visible);
    let book = json!({"book":"test-book"});
    let toc = Commands
        .execute(state, ctx, None, command("kb.toc", "toc", &book))
        .await
        .unwrap();
    assert_eq!(toc.ok, visible);
    if !visible {
        assert!(toc.data.is_null() && toc.text.is_none());
    }

    let page = json!({"book":"test-book","page":"item"});
    let read = Commands
        .execute(state, ctx, None, command("kb.read", "read", &page))
        .await;
    if visible {
        assert_eq!(read.unwrap().data["page"]["content"], "合成撤回正文");
    } else {
        let denied = read.unwrap();
        assert!(!denied.ok);
        assert!(denied.text.is_none() && denied.data.is_null());
        assert!(
            denied
                .error
                .is_some_and(|message| message.contains("未找到知识库"))
        );
    }
}

async fn retention(db: Database, mode: &'static str) {
    let store = db.store().await;
    let ctx = trusted(db.wid, "CLI", "/kb").await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    // D27 may already be installed on the integration branch.
    let installed: bool =
        sqlx::query_scalar("SELECT to_regclass('app.memory_documents') IS NOT NULL")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    if !installed {
        sqlx::raw_sql("CREATE TABLE app.memory_documents(
            wid uuid,id text,workspace_id text,owner_user_id text,scope text,bot_id text,title text,
            storage_key text,content_hash text,source_json text,status text,created_at bigint,updated_at bigint,
            version bigint,book_id text,page_slug text,page_order bigint,summary text,access_level text,
            legacy_seq bigint,PRIMARY KEY(wid,id));
          CREATE TABLE app.memory_content(wid uuid,document_id text,content text,PRIMARY KEY(wid,document_id));
          SELECT control.protect(t),control.guard(t) FROM unnest(ARRAY['app.memory_documents','app.memory_content']::regclass[]) t;
          SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';
          SELECT control.attach_library_sources();").execute(&db.admin).await.unwrap();
    }
    db.seed(&store,&ctx,&fence,r#"
        INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
          VALUES(app.current_wid(),'book','w','local-owner','test-book','可见性试验','','workspace','active',1,1,1,'project');
        INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,version,book_id,page_slug,page_order,summary,access_level,legacy_seq)
          VALUES(app.current_wid(),'doc','personal','local-owner','workspace','演示','memory/doc',repeat('a',64),'{}','active',1,1,1,'book','item',0,'合成撤回摘要','L3',1);
        INSERT INTO app.memory_content VALUES(app.current_wid(),'doc','合成撤回正文');
        INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','project','["合成撤回别名"]','合成撤回未决事项',true,1,'[]','[]',1,'{}',1);
        INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,source_ref) VALUES(app.current_wid(),'chapter','book',true,'document:doc');
        INSERT INTO app.document_chunks VALUES(app.current_wid(),'doc',0,'',1,1,'合成撤回正文','a',1);
        INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at) VALUES(app.current_wid(),'ch','f','fixture',0,0);
        INSERT INTO app.library_inputs VALUES(app.current_wid(),'document:doc','ch');
        INSERT INTO app.library_command_receipts VALUES(app.current_wid(),repeat('r',64),repeat('a',64),1);
        INSERT INTO app.library_command_results VALUES(app.current_wid(),repeat('r',64),'fixture');
        INSERT INTO app.library_command_refs VALUES(app.current_wid(),repeat('r',64),'book','doc');
    "#).await;
    let m = Memory::default();
    m.0.lock().unwrap().push((
        "book".into(),
        Page {
            id: "doc".into(),
            title: "演示".into(),
            slug: "item".into(),
            summary: "合成撤回摘要".into(),
            content: "合成撤回正文".into(),
            version: 1,
            ..Default::default()
        },
    ));
    let state = command_tests::app(db.wid, store.clone(), &m);
    views(&state, &ctx, true).await;
    let metadata = || {
        sqlx::query_as::<_, (String, Value, i64)>(
            "SELECT summary,
        (SELECT to_jsonb(m)-'wid' FROM app.matter_pages m WHERE document_id='doc'),
        (SELECT count(*) FROM app.library_reading) FROM app.memory_documents WHERE id='doc'",
        )
        .fetch_one(&db.admin)
    };
    let original = metadata().await.unwrap();
    if mode != "direct" {
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.memory_documents SET status='deleted',version=version+1",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.library_invalidate("doc", true).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(metadata().await.unwrap(), original);
        views(&state, &ctx, false).await;
    }
    if mode == "undo" {
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.kb_books SET status='deleted' WHERE id='book';
            UPDATE app.memory_documents SET status='active',version=version+1",
        )
        .await;
        assert_eq!(metadata().await.unwrap(), original);
        views(&state, &ctx, true).await;
        assert_eq!(m.1.lock().unwrap().len(), 0);
        return;
    }
    db.seed(
        &store,
        &ctx,
        &fence,
        if mode == "direct" {
            "UPDATE app.memory_content SET content=''"
        } else {
            "DELETE FROM app.memory_content"
        },
    )
    .await;
    views(&state, &ctx, false).await;
    let counts:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.matter_pages)
          +(SELECT count(*) FROM app.library_reading)+(SELECT count(*) FROM app.library_inputs)
          +(SELECT count(*) FROM app.library_drafts)+(SELECT count(*) FROM app.library_work)
          +(SELECT count(*) FROM app.library_command_results)+(SELECT count(*) FROM app.library_command_refs)
          +(SELECT count(*) FROM app.library_page_catalog)+(SELECT count(*) FROM app.document_chunks)
          +(SELECT count(*) FROM app.memory_documents WHERE summary<>'')")
        .fetch_one(&db.admin).await.unwrap();
    assert_eq!(counts, 0);
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT quote_ident(tablename) FROM pg_tables WHERE schemaname='app'")
            .fetch_all(&db.admin)
            .await
            .unwrap();
    for table in tables {
        let found: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT FROM app.{table} t WHERE to_jsonb(t)::text LIKE '%合成撤回%')"
        ))
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!found, "{table}");
    }
}

#[tokio::test]
async fn reversible_delete_restores_the_same_matter_without_reorganizing() {
    isolated(|db| retention(db, "undo")).await;
}
#[tokio::test]
async fn purge_after_soft_delete_erases_the_hidden_matter() {
    isolated(|db| retention(db, "purge")).await;
}
#[tokio::test]
async fn direct_erasure_revokes_all_views_even_for_a_cached_active_header() {
    isolated(|db| retention(db, "direct")).await;
}
