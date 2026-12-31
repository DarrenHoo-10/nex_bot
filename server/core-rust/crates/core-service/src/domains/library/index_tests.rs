use super::*;
use crate::http::jobs::{Phase, Run};
use core_store::postgres::fixture::Database;

async fn start(db: &Database) -> (AppState, Memory, WorkspaceContext, WriteFence) {
    let ctx = trusted(db.wid, "JOB", "/recovery").await;
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let m = Memory::default();
    m.4.store(true, Ordering::SeqCst);
    (command_tests::app(db.wid, store, &m), m, ctx, fence)
}

async fn run(state: &AppState, ctx: &WorkspaceContext, fence: &WriteFence, phase: Phase) {
    let job = JOBS.iter().find(|j| j.name == "library.index").unwrap().run;
    job(Run {
        state: state.clone(),
        context: ctx.clone(),
        fence: fence.clone(),
        phase,
        stop: CancellationToken::new(),
    })
    .await
    .unwrap();
}

const NOTE_TICKET: &str = "INSERT INTO app.library_work(wid,kind,ref)
    VALUES(app.current_wid(),'note','note')";

fn note() -> Value {
    json!({"id":"note","version":5,"title":"合成笔记","aliases":["合成别名"],
        "content":"可检索首行\r\n这行不能送给模型","sensitivity":"normal"})
}

#[tokio::test]
async fn note_first_line_searchable_with_header_only_catalog() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = start(&db).await;
        let query = "可检索首行";
        m.6.lock().unwrap().notes.push(note());
        m.6.lock().unwrap().match_text = Some(query.into());
        let store = state.store().unwrap();
        let catalog = m
            .catalog(&mut store.read(&ctx).await.unwrap())
            .await
            .unwrap();
        assert!(catalog.notes[0].get("content").is_none());
        // A note without any projection is discovered even without a ticket.
        run(&state, &ctx, &fence, Phase::Recover).await;
        run(&state, &ctx, &fence, Phase::Tick).await;
        {
            let fixture = m.6.lock().unwrap();
            assert_eq!(fixture.reads, 3); // scan, before embedding, after embedding
            assert_eq!(
                fixture.embedded,
                [
                    "合成笔记\n合成别名\n可检索首行",
                    "合成笔记",
                    "合成别名",
                    query
                ]
            );
        }
        // D27's matter-piece search consumes these rows by position and hash.
        let v = m
            .embed(&[query.to_owned()])
            .await
            .unwrap()
            .unwrap()
            .pop()
            .unwrap();
        let hits = store
            .read(&ctx)
            .await
            .unwrap()
            .library_vectors(&["note".into()], &v)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| m.similarity(&v, &r.bytes).unwrap() > 0.9)
            .map(|r| (r.id, r.chunk, r.line, r.digest))
            .collect::<Vec<_>>();
        assert_eq!(hits, vec![("note".to_owned(), -1, 3, hash(query))]);
    })
    .await;
}

#[tokio::test]
async fn note_changed_version_or_revocation_during_embedding_retires_only_that_result() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = start(&db).await;
        let store = state.store().unwrap();
        run(&state, &ctx, &fence, Phase::Recover).await;
        let changes: [fn(&mut Vec<Value>); 3] = [
            |v| v[0]["version"] = json!(6), // same first line
            |v| v[0]["hidden"] = json!(true),
            |v| v.clear(),
        ];
        for change in changes {
            {
                let mut fixture = m.6.lock().unwrap();
                fixture.notes = vec![note()];
                fixture.change_on_embed = Some(change);
            }
            db.seed(store, &ctx, &fence, NOTE_TICKET).await;
            run(&state, &ctx, &fence, Phase::Tick).await;
            let counts: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM app.library_work),
                        (SELECT count(*) FROM app.matter_vectors)",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(counts, (0, 0));
        }
        assert_eq!(m.2.load(Ordering::SeqCst), 3);
        assert_eq!(m.6.lock().unwrap().reads, 6);
        // No access and non-normal sensitivity both prevent dispatch.
        for field in ["hidden", "sensitivity"] {
            let mut n = note();
            n[field] = if field == "hidden" {
                json!(true)
            } else {
                json!("private")
            };
            m.6.lock().unwrap().notes = vec![n];
            db.seed(store, &ctx, &fence, NOTE_TICKET).await;
            run(&state, &ctx, &fence, Phase::Tick).await;
        }
        assert_eq!(m.2.load(Ordering::SeqCst), 3);
    })
    .await;
}

async fn seed_runtime_projections(
    db: &Database,
    state: &AppState,
    m: &Memory,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
) {
    let store = state.store().unwrap();
    db.seed(store,ctx,fence,
        "INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,index_document_id,status,version,created_at,updated_at)
         VALUES(app.current_wid(),'book','w','local-owner','book','合成书','','workspace','a','active',1,1,1)").await;
    let book = Book {
        id: "book".into(),
        scope: "workspace".into(),
        index_document_id: Some("a".into()),
        ..Default::default()
    };
    let mut tx = store.write(ctx, fence).await.unwrap();
    tx.ensure_library_settings().await.unwrap();
    for id in ["a", "b", "c", "d", "e"] {
        let page = Page {
            id: id.into(),
            title: format!("页{id}"),
            slug: id.into(),
            version: 1,
            updated_at: 1,
            content: format!("正文{id}"),
            ..Default::default()
        };
        m.0.lock().unwrap().push((book.id.clone(), page.clone()));
        // The fixture is already in runtime. Build a complete reference
        // projection before introducing the post-import differences.
        tx.library_invalidate(id, false).await.unwrap();
        let t = tx.library_ticket(id).await.unwrap().unwrap();
        let lines = work::lines(&page.title, "", &[], Some(&page.content), m);
        let vectors = lines
            .iter()
            .map(|_| Vector {
                model: "demo".into(),
                values: vec![0.75],
            })
            .collect::<Vec<_>>();
        assert!(
            tx.library_finish_index(&t, Some(&page), &lines, &vectors, 123)
                .await
                .unwrap()
        );
        tx.library_cache_pages(&book, &[page]).await.unwrap();
    }
    tx.commit().await.unwrap();
    db.seed(store,ctx,fence,
        "DELETE FROM app.document_chunks WHERE document_id='b';
         UPDATE app.document_chunks SET content_hash='stale',content='旧内容' WHERE document_id='e';
         UPDATE app.document_chunk_vectors SET line_hash='stale' WHERE document_id='e';
         UPDATE app.library_page_catalog SET meta='{}' WHERE document_id='e';
         INSERT INTO app.document_chunks VALUES(app.current_wid(),'orphan',0,'',1,1,'已移除','old',0);
         INSERT INTO app.matter_vectors VALUES(app.current_wid(),'orphan',0,'demo',1,decode('0000803f','hex'),'old');
         INSERT INTO app.library_vector_scan(wid,after_id,finished) VALUES(app.current_wid(),'z',true)").await;
}

#[tokio::test]
async fn imported_index_resumes_only_differences_and_audits_once() {
    isolated(|db| async move {
        let (state,m,ctx,fence)=start(&db).await;
        seed_runtime_projections(&db,&state,&m,&ctx,&fence).await;
        run(&state,&ctx,&fence,Phase::Recover).await;
        let progress=||sqlx::query_as::<_,(String,i64,i64,i64)>(
            "SELECT after_id,checked,(SELECT count(*) FROM app.library_work),
                (SELECT count(*) FROM app.library_index_audit)
             FROM app.library_vector_scan").fetch_one(&db.admin);
        assert_eq!(progress().await.unwrap(),("d".into(),4,1,0));
        // Interrupt the final group before commit. The first group's durable
        // ticket must survive, while its successor and the audit roll back.
        let mut tx=state.store().unwrap().write(&ctx,&fence).await.unwrap();
        tx.library_scan_missing(&m).await.unwrap();
        drop(tx);
        assert_eq!(progress().await.unwrap(),("d".into(),4,1,0));
        drop(state);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'
             WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        let state=command_tests::app(db.wid,db.fresh_store().await,&m);
        let fence=ctx.claim(state.store().unwrap(),&call()).await.unwrap();
        run(&state,&ctx,&fence,Phase::Recover).await;
        run(&state,&ctx,&fence,Phase::Tick).await;
        run(&state,&ctx,&fence,Phase::Recover).await;
        assert_eq!(progress().await.unwrap(),("".into(),6,0,1));
        let audit:(i64,i64,i64,i64,i64,i64,i64)=sqlx::query_as(
            "SELECT checked,written,deleted,missing,changed,extra,queued FROM app.library_index_audit")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(audit,(6,4,1,1,1,1,2));
        let counts:(i64,i64,i64,i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM app.document_chunks WHERE content='正文'||document_id
                AND content_hash<>'stale'),
            (SELECT count(*) FROM app.library_page_catalog WHERE meta<>'{}'),
            (SELECT count(*) FROM app.document_chunk_vectors WHERE updated_at=123),
            (SELECT count(*) FROM app.document_chunk_vectors WHERE updated_at<>123
                AND line_hash<>'stale'),
            (SELECT count(*) FROM app.matter_vectors WHERE document_id<>'orphan')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(5,5,3,2,10));
        assert_eq!(m.6.lock().unwrap().embedded,["正文b","正文e"]);
        assert_eq!(m.2.load(Ordering::SeqCst),2);
    }).await;
}

#[tokio::test]
async fn scan_preserves_matching_models_and_recomputes_old_parked_batches() {
    isolated(|db| async move {
        let (state, m, ctx, fence) = start(&db).await;
        let store = state.store().unwrap();
        for id in ["closed", "flight", "note"] {
            let mut n = note();
            n["id"] = json!(id);
            m.6.lock().unwrap().notes.push(n);
        }
        // Only the first-line vector exists. Keep it even though a stale
        // model at that position sorts first. Remove the extra piece.
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.matter_vectors VALUES
            (app.current_wid(),'note',3,'a',1,decode('0000803f','hex'),'old'),
            (app.current_wid(),'note',3,'z',1,decode('0000403f','hex'),'{}'),
            (app.current_wid(),'note',9,'z',1,decode('0000803f','hex'),'extra');
            INSERT INTO app.library_work(wid,kind,ref,due_at) VALUES
            (app.current_wid(),'note','closed',9223372036854775807),
            (app.current_wid(),'note','flight',9223372036854775807)",
                hash("可检索首行")
            ),
        )
        .await;
        run(&state, &ctx, &fence, Phase::Recover).await;
        run(&state, &ctx, &fence, Phase::Tick).await;
        let state_counts: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.library_work WHERE due_at=9223372036854775807),
             (SELECT count(DISTINCT document_id) FROM app.matter_vectors WHERE document_id IN ('flight','closed')),
             (SELECT count(*) FROM app.matter_vectors WHERE document_id='note'),
             (SELECT count(*) FROM app.matter_vectors WHERE model='z' AND piece=3
                AND vector=decode('0000403f','hex'))",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state_counts, (0, 2, 4, 1));
        assert_eq!(
            &m.6.lock().unwrap().embedded[8..],
            ["合成笔记\n合成别名\n可检索首行", "合成笔记", "合成别名"]
        );
        assert_eq!(m.2.load(Ordering::SeqCst), 3);
    })
    .await;
}

#[tokio::test]
async fn cutover_scan_removes_deleted_and_cleared_sources_without_reembedding_them() {
    async fn scenario(db: Database) {
        let (state, m, ctx, fence) = start(&db).await;
        seed_runtime_projections(&db, &state, &m, &ctx, &fence).await;
        // The D27 live cursor omits the deleted document, one with a
        // cleared body and one whose content row is gone. The old imported
        // projections still have entries for all three.
        {
            let mut docs = m.0.lock().unwrap();
            docs.retain(|(_, p)| p.id != "a" && p.id != "d");
            docs.iter_mut()
                .find(|(_, p)| p.id == "c")
                .unwrap()
                .1
                .content
                .clear();
        }
        for _ in 0..2 {
            run(&state, &ctx, &fence, Phase::Recover).await;
        }
        run(&state, &ctx, &fence, Phase::Tick).await;
        let old: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (
            SELECT document_id FROM app.library_page_catalog
            UNION ALL SELECT document_id FROM app.document_chunks
            UNION ALL SELECT document_id FROM app.document_chunk_vectors
            UNION ALL SELECT document_id FROM app.matter_vectors
            UNION ALL SELECT ref FROM app.library_work
            ) remaining WHERE document_id IN ('a','c','d')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(old, 0);
        assert_eq!(m.6.lock().unwrap().embedded, ["正文b", "正文e"]);
    }
    isolated(scenario).await;
}
