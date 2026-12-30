use axum::{Json, Router, http::StatusCode, routing::post};
use core_domain::{
    domains::{
        library as lib,
        memory::{Filter, MemoryPorts, Pool, Reader, Reply, Retrieval, Work},
    },
    legacy_crypto::WorkspaceCipher,
    zone::Zone,
};
use core_service::domains::memory::{Config, JournalState, Providers, Search};
use core_store::{
    Store,
    postgres::{
        PgRead, PgWrite,
        fixture::{call, isolated},
    },
    test_support::workspace,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

struct NoopPorts;
impl MemoryPorts<PgRead, PgWrite> for NoopPorts {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, _: &'a Work) -> Reply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn test_config() -> Config {
    Config {
        cipher: Arc::new(WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap()),
        zone: Arc::new(Zone::parse("Asia/Shanghai").unwrap()),
        journal_state: Arc::new(JournalState::default()),
        allow_local: true,
        journal: PathBuf::new(),
        ports: Arc::new(NoopPorts),
        erasers: None,
        chat: None,
    }
}

async fn wait_for_usage_rows(pool: &sqlx::PgPool, wid: Uuid, expected: i64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM app.assistant_usage WHERE wid = $1")
                .bind(wid)
                .fetch_one(pool)
                .await
                .unwrap();
        if count >= expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} usage rows, saw {count}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn measured_providers_cover_search_backfill_find_and_library_without_duplicates() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cfg = test_config();

        // Mode: 0 = ok, 1 = embed slow (triggers outer timeout) + rerank 500, 2 = embed 500.
        let mode = Arc::new(AtomicU8::new(0));
        let embed_mode = mode.clone();
        let rerank_mode = mode.clone();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/embeddings",
                post(move |Json(v): Json<Value>| {
                    let embed_mode = embed_mode.clone();
                    async move {
                        match embed_mode.load(Ordering::Acquire) {
                            1 => {
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                (StatusCode::OK, Json(json!({})))
                            }
                            2 => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": true}))),
                            _ => {
                                let n = v["input"].as_array().map_or(0, Vec::len);
                                let data: Vec<Value> = (0..n)
                                    .map(|i| json!({"index": i, "embedding": [1.0, 0.0]}))
                                    .collect();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "data": data,
                                        "usage": {"prompt_tokens": (n as i64) * 17}
                                    })),
                                )
                            }
                        }
                    }
                }),
            )
            .route(
                "/rerank",
                post(move |Json(v): Json<Value>| {
                    let rerank_mode = rerank_mode.clone();
                    async move {
                        if rerank_mode.load(Ordering::Acquire) == 1 {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({"err": "rerank down"})),
                            );
                        }
                        let n = v["documents"].as_array().map_or(0, Vec::len);
                        let results: Vec<Value> = (0..n)
                            .map(|i| json!({"index": i, "relevance_score": 0.92}))
                            .collect();
                        (
                            StatusCode::OK,
                            Json(json!({
                                "results": results,
                                "meta": {"tokens": {"input_tokens": 29}}
                            })),
                        )
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot-a','fixture','active');
                 INSERT INTO app.memory_retrieval_settings
                   (wid, kind, enabled, format, base_url, model, dimensions, version, updated_at)
                 VALUES
                   (app.current_wid(), 'embedding', 1, NULL, '{url}', 'embed-v1', 2, 1, 1),
                   (app.current_wid(), 'rerank', 1, 'cohere', '{url}', 'rerank-v1', NULL, 1, 1);
                 INSERT INTO app.memory_documents
                   (wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
                 VALUES
                   (app.current_wid(),'doc1','personal','fixture','workspace','周报','k',repeat('a',64),'{{}}','active',1,1,'L2');
                 INSERT INTO app.memory_content VALUES
                   (app.current_wid(),'doc1','UNIQUE_SENSITIVE_DOC_BODY_9489 UNIQUE_SENSITIVE_QUERY_9489 周报');
                 INSERT INTO app.workspace_memories
                   (wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
                 VALUES
                   (app.current_wid(),'note1','personal','fixture','workspace','fact','补向量','UNIQUE_SENSITIVE_NOTE_BODY_9489',repeat('1',64),3,3);"
            ),
        )
        .await;

        let load_measured = |bot: &str, source: &'static str| {
            let store = store.clone();
            let ctx = ctx.clone();
            let cfg = &cfg;
            let bot = bot.to_owned();
            async move {
                let mut tx = store.read(&ctx).await.unwrap();
                let p = Providers::load(&mut tx, "fixture", cfg).await.unwrap();
                drop(tx);
                p.measured(&store, &ctx, &bot, source)
            }
        };

        // 1. Search::retrieve success: MUST record exactly 1 embed + 1 rerank (no legacy duplicate).
        let providers = load_measured("bot-a", "recall").await;
        let reader = Reader {
            owner: "fixture",
            bot: "bot-a",
            public: false,
            search_allowed: true,
        };
        let search = Search {
            store: &store,
            ctx: &ctx,
            reader: reader.clone(),
            providers: &providers,
        };
        let res = search
            .retrieve("周报 UNIQUE_SENSITIVE_QUERY_9489", &[Pool::Document], &Filter::default(), 10)
            .await
            .unwrap();
        assert!(res.vector && res.reranked && res.degraded.is_empty());
        wait_for_usage_rows(&db.admin, db.wid, 2).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM app.assistant_usage WHERE wid = $1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 2, "search must not duplicate retrieval usage rows");

        // 2. Search::retrieve with 2s embed timeout (outer timeout_at drops future) + rerank 500 failure.
        mode.store(1, Ordering::Release);
        let degraded_res = search
            .retrieve("周报", &[Pool::Document], &Filter::default(), 10)
            .await
            .unwrap();
        assert_eq!(degraded_res.degraded, vec!["embedding", "rerank"]);
        wait_for_usage_rows(&db.admin, db.wid, 4).await;
        tokio::time::sleep(Duration::from_millis(120)).await;

        let search_rows: Vec<(String, String, String, bool, i64, Option<i64>, Option<String>)> =
            sqlx::query_as(
                "SELECT purpose, status, call_source, degraded, input_tokens, duration_ms, task_id
                 FROM app.assistant_usage
                 WHERE wid = $1 AND bot_id = 'bot-a'
                 ORDER BY purpose, status",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
        assert_eq!(search_rows.len(), 4);
        // embed succeeded
        assert_eq!((search_rows[0].0.as_str(), search_rows[0].1.as_str(), search_rows[0].3, search_rows[0].4), ("embed", "succeeded", false, 17));
        assert!(search_rows[0].6.as_deref().is_some_and(|t| t.starts_with("recall:")));
        // embed timeout (dropped by 2s timeout_at -> duration_ms >= 1500)
        assert_eq!((search_rows[1].0.as_str(), search_rows[1].1.as_str(), search_rows[1].3, search_rows[1].4), ("embed", "timeout", true, 0));
        assert!(search_rows[1].5.is_some_and(|d| d >= 1500), "timeout duration_ms={:?}", search_rows[1].5);
        assert!(search_rows[1].6.as_deref().is_some_and(|t| t.starts_with("recall:")));
        // rerank failed (HTTP 500)
        assert_eq!((search_rows[2].0.as_str(), search_rows[2].1.as_str(), search_rows[2].3, search_rows[2].4), ("rerank", "failed", true, 0));
        assert!(search_rows[2].6.as_deref().is_some_and(|t| t.starts_with("recall:")));
        // rerank succeeded
        assert_eq!((search_rows[3].0.as_str(), search_rows[3].1.as_str(), search_rows[3].3, search_rows[3].4), ("rerank", "succeeded", false, 29));

        // 3. Backfill (Search::embed with items/embed): succeeds once, then fails once (task_id IS NULL, degraded=false).
        mode.store(0, Ordering::Release);
        let backfill = load_measured("", "items/embed").await;
        let embed_search = Search {
            store: &store,
            ctx: &ctx,
            reader: Reader::owner("fixture"),
            providers: &backfill,
        };
        let embedded = embed_search.embed(&fence, Pool::Note, 8).await.unwrap();
        assert_eq!(embedded["embedded"], 1);
        wait_for_usage_rows(&db.admin, db.wid, 5).await;

        mode.store(2, Ordering::Release);
        assert!(backfill.embed(&["重试补向量".into()]).await.is_err());
        wait_for_usage_rows(&db.admin, db.wid, 6).await;

        // 4. A shorter outer budget expires while the provider's own deadline
        // is still in the future. Dropping the same call early is a cancellation.
        mode.store(1, Ordering::Release);
        let find_providers = load_measured("", "find").await;
        let timed_out = Providers::timeout(
            Duration::from_millis(80),
            Providers::timeout_at(
                Instant::now() + Duration::from_secs(2),
                find_providers.embed(&["nex find query".into()]),
            ),
        )
        .await;
        assert!(timed_out.is_err());
        let texts = ["UNIQUE_SENSITIVE_CANCELLED_9489".into()];
        tokio::select! {
            biased;
            _ = Providers::timeout(Duration::from_secs(2), find_providers.embed(&texts)) => {
                panic!("slow request should still be pending");
            }
            _ = std::future::ready(()) => {}
        }
        wait_for_usage_rows(&db.admin, db.wid, 8).await;
        let find_rows: Vec<(String, bool)> = sqlx::query_as(
            "SELECT status, degraded FROM app.assistant_usage
             WHERE wid = $1 AND call_source = 'find' ORDER BY status",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(find_rows, [("cancelled".to_owned(), false), ("timeout".to_owned(), true)]);

        // Library chunked embed (10 texts -> 2 HTTP calls) + rerank.
        mode.store(0, Ordering::Release);
        let lib_providers = load_measured("", "library").await;
        let ten: Vec<String> = (0..10).map(|i| format!("chunk {i}")).collect();
        assert_eq!(
            lib::Retrieval::embed(&lib_providers, &ten)
                .await
                .unwrap()
                .unwrap()
                .len(),
            10
        );
        assert_eq!(
            lib::Retrieval::rerank(&lib_providers, "q", &["d".into()])
                .await
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        wait_for_usage_rows(&db.admin, db.wid, 11).await;

        // 5. Unmeasured Providers and secret-blocked payloads MUST write 0 rows.
        let mut tx = store.read(&ctx).await.unwrap();
        let unmeasured = Providers::load(&mut tx, "fixture", &cfg).await.unwrap();
        drop(tx);
        assert!(unmeasured.embed(&["unmeasured".into()]).await.unwrap().is_some());
        assert!(
            lib_providers
                .embed(&["api_key=synthetic-for-test".into()])
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        let total: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM app.assistant_usage WHERE wid = $1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(total, 11);

        // 6. Verify backend statistics aggregate every flow and never persist raw input text.
        let stats = store
            .read(&ctx)
            .await
            .unwrap()
            .retrieval_statistics("fixture", None, 7, &cfg.zone)
            .await
            .unwrap();
        assert_eq!(stats["totals"]["calls"], 10);
        assert_eq!(stats["totals"]["cancelled"], 1);
        assert_eq!(stats["totals"]["succeeded"], 6);
        assert_eq!(stats["totals"]["failed"], 2);
        assert_eq!(stats["totals"]["timeout"], 2);
        assert_eq!(stats["totals"]["degraded"], 3);

        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM app.assistant_usage u
             WHERE u.wid = $1
               AND (
                 to_jsonb(u)::text LIKE '%UNIQUE_SENSITIVE_%'
                 OR to_jsonb(u)::text LIKE '%synthetic-for-test%'
               )",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(leaked, 0);

        server.abort();
    })
    .await;
}

#[tokio::test]
async fn burst_queues_while_the_writer_is_busy_and_retries_only_the_insert() {
    use std::sync::atomic::AtomicUsize;

    isolated(|db| async move {
        let store = db.single_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let app = Router::new().route(
            "/embeddings",
            post(move || {
                seen.fetch_add(1, Ordering::Relaxed);
                async { Json(json!({"data": [{"index": 0, "embedding": [1.0, 0.0]}]})) }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
                 INSERT INTO app.memory_retrieval_settings
                   (wid,kind,enabled,base_url,model,dimensions,version,updated_at)
                 VALUES(app.current_wid(),'embedding',1,'{url}','burst',2,1,1)"
            ),
        )
        .await;
        // A sequence survives rollback. Force two transient failures before
        // allowing the first statement through, with no database locks.
        sqlx::raw_sql(
            "CREATE SEQUENCE app.usage_inserts;
             CREATE FUNCTION app.busy_usage() RETURNS trigger LANGUAGE plpgsql
             SECURITY DEFINER SET search_path=pg_catalog AS $$
             BEGIN
               IF nextval('app.usage_inserts') NOT BETWEEN 3 AND 99 THEN
                 RAISE EXCEPTION 'busy' USING ERRCODE='55P03';
               END IF;
               RETURN NULL;
             END $$;
             CREATE TRIGGER busy_usage BEFORE INSERT ON app.assistant_usage
               FOR EACH STATEMENT EXECUTE FUNCTION app.busy_usage();",
        )
        .execute(&db.admin)
        .await
        .unwrap();

        // Hold the only connection until all provider results have returned.
        let mut read = store.read(&ctx).await.unwrap();
        let providers = Providers::load(&mut read, "fixture", &test_config())
            .await
            .unwrap()
            .measured(&store, &ctx, "", "find");
        let texts = ["burst".to_owned()];
        let results =
            futures_util::future::join_all((0..48).map(|_| providers.embed(&texts))).await;
        drop(read);
        assert!(
            results
                .iter()
                .all(|response| matches!(response, Ok(Some(_))))
        );
        wait_for_usage_rows(&db.admin, db.wid, 48).await;
        let (calls, transactions, statements): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), count(DISTINCT xmin::text), (SELECT last_value FROM app.usage_inserts)
             FROM app.assistant_usage WHERE wid = $1 AND status = 'succeeded'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(calls, 48);
        assert!(transactions < calls);
        assert_eq!(statements, transactions + 2);
        assert_eq!(requests.load(Ordering::Relaxed), 48);

        // A persistent failure exhausts the retry budget, counts the lost
        // attempt, and leaves the provider response unaffected.
        sqlx::query("SELECT setval('app.usage_inserts', 100)")
            .execute(&db.admin)
            .await
            .unwrap();
        let before = Providers::retrieval_usage_losses().1;
        assert!(providers.embed(&texts).await.unwrap().is_some());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Providers::retrieval_usage_losses().1 == before {
            assert!(Instant::now() < deadline, "expected unconfirmed write");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let attempts: i64 = sqlx::query_scalar("SELECT last_value FROM app.usage_inserts")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(attempts, 103);
        assert_eq!(requests.load(Ordering::Relaxed), 49);
        server.abort();
    })
    .await;
}
