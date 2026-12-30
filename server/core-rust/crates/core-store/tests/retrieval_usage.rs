#![cfg(feature = "test-support")]

use core_domain::{
    CoreError,
    domains::{memory::now, vault::Masks},
    zone::Zone,
};
use core_store::{
    Store, WriteTx,
    domains::memory::RetrievalUsage,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use uuid::Uuid;

#[tokio::test]
async fn retrieval_usage_migration_validation_health_and_statistics() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let zone = Zone::parse("Asia/Shanghai").unwrap();
        let at = now();

        // 1. Verify migration 1049 installed all retrieval telemetry columns.
        let cols: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text
             FROM information_schema.columns
             WHERE table_schema = 'app'
               AND table_name = 'assistant_usage'
               AND column_name IN ('duration_ms', 'provider_source', 'call_source', 'degraded')
             ORDER BY column_name",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            cols,
            vec!["call_source", "degraded", "duration_ms", "provider_source"]
        );

        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES
               (app.current_wid(),'fixture','active'),
               (app.current_wid(),'other','active');
             INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES
               (app.current_wid(),'bot-a','fixture','active'),
               (app.current_wid(),'bot-retired','fixture','archived'),
               (app.current_wid(),'bot-other','other','active');",
        )
        .await;

        // 2. Validation and authorization guards on record_retrieval_usage.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.record_retrieval_usage(
                "local-owner",
                "bot-a",
                "embed",
                "m",
                "custom",
                "recall",
                "succeeded",
                false,
                true,
                10,
                10,
                15,
                at,
            )
            .await
            .unwrap_err(),
            CoreError::Forbidden
        );
        for bad in [
            tx.record_retrieval_usage(
                "fixture",
                "bot-a",
                "retain",
                "m",
                "custom",
                "recall",
                "succeeded",
                false,
                true,
                0,
                0,
                10,
                at,
            )
            .await,
            tx.record_retrieval_usage(
                "fixture",
                "bot-a",
                "embed",
                "m",
                "unknown",
                "recall",
                "succeeded",
                false,
                true,
                0,
                0,
                10,
                at,
            )
            .await,
            tx.record_retrieval_usage(
                "fixture",
                "bot-a",
                "embed",
                "m",
                "custom",
                "recall",
                "running",
                false,
                true,
                0,
                0,
                10,
                at,
            )
            .await,
            tx.record_retrieval_usage(
                "fixture",
                "bot-a",
                "embed",
                "m",
                "custom",
                "   ",
                "succeeded",
                false,
                true,
                0,
                0,
                10,
                at,
            )
            .await,
            tx.record_retrieval_usage(
                "fixture",
                "bot-a",
                "embed",
                "m",
                "custom",
                "recall",
                "succeeded",
                false,
                true,
                0,
                0,
                -1,
                at,
            )
            .await,
        ] {
            assert_eq!(bad.unwrap_err(), CoreError::Invalid);
        }

        // Empty bot -> "workspace", empty model -> "(default)", recall=false -> task_id IS NULL.
        tx.record_retrieval_usage(
            "fixture",
            "   ",
            "rerank",
            "",
            "default",
            "library_search",
            "succeeded",
            false,
            true,
            20,
            25,
            250,
            at,
        )
        .await
        .unwrap();
        tx.record_retrieval_usage(
            "fixture",
            "",
            "embed",
            "default-embed",
            "default",
            "find",
            "succeeded",
            false,
            true,
            20,
            25,
            80,
            at,
        )
        .await
        .unwrap();
        tx.record_retrieval_usage(
            "fixture",
            "",
            "embed",
            "default-embed",
            "default",
            "library_index",
            "failed",
            false,
            false,
            30,
            0,
            35,
            at,
        )
        .await
        .unwrap();
        tx.record_retrieval_usage(
            "fixture",
            "bot-a",
            "embed",
            "custom-embed",
            "custom",
            "recall",
            "succeeded",
            false,
            true,
            40,
            40,
            120,
            at,
        )
        .await
        .unwrap();
        tx.record_retrieval_usage(
            "fixture",
            "bot-a",
            "rerank",
            "default-rerank",
            "default",
            "recall",
            "timeout",
            true,
            true,
            50,
            0,
            2005,
            at,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Seed existing non-retrieval LLM usage, retired/other-owner bot rows, and a forgotten task row.
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.assistant_usage(wid,id,bot_id,task_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at,finished_at,duration_ms,provider_source,call_source,degraded)
                 VALUES
                   (app.current_wid(),'llm-retain','bot-a',NULL,'retain','chat-m','succeeded',10,10,1,{at},{at},NULL,NULL,NULL,false),
                   (app.current_wid(),'llm-compact','bot-a',NULL,'compact','chat-m','succeeded',10,10,NULL,{at},{at},NULL,NULL,NULL,false),
                   (app.current_wid(),'llm-topic','bot-a',NULL,'topic','chat-m','succeeded',10,10,NULL,{at},{at},NULL,NULL,NULL,false),
                   (app.current_wid(),'retired-embed','bot-retired','recall:r','embed','m','failed',0,0,0,{at},{at},999,'custom','recall',true),
                   (app.current_wid(),'other-embed','bot-other','recall:o','embed','m','failed',0,0,0,{at},{at},888,'custom','recall',true),
                   (app.current_wid(),'forgotten-embed','bot-a','task-gone','embed','m','succeeded',0,99,0,{at},{at},500,'custom','recall',false);
                 INSERT INTO app.memory_forgotten_tasks(wid,task_id)
                 VALUES (app.current_wid(),'task-gone');"
            ),
        )
        .await;

        // Verify normalized values in storage.
        let normalized: (String, String, Option<String>, i64) = sqlx::query_as(
            "SELECT bot_id, model, task_id, finished_at - created_at
             FROM app.assistant_usage
             WHERE wid = $1 AND call_source = 'library_search'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(normalized.0, "workspace");
        assert_eq!(normalized.1, "(default)");
        assert!(
            normalized
                .2
                .as_deref()
                .is_some_and(|t| t.starts_with("library_search:"))
        );
        assert_eq!(normalized.3, 250);

        let bg_task: Option<String> = sqlx::query_scalar(
            "SELECT task_id FROM app.assistant_usage
             WHERE wid = $1 AND call_source = 'library_index'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(bg_task.is_none());

        // 3. Verify workspace summary (days=0 -> default 7d window) preserves existing fields and adds retrieval stats.
        let mut read = store.read(&ctx).await.unwrap();
        let summary = read
            .memory_statistics("fixture", None, 0, &zone)
            .await
            .unwrap();
        // Existing totalTokens: retain(11) + topic(10) + bot-a embed(40) + bot-a rerank(0) = 61;
        // compact excluded; workspace/retired/other/forgotten excluded.
        // incomplete: true because llm-topic has output_tokens IS NULL (retrieval rows have non-NULL 0).
        assert_eq!(summary["totalTokens"], 61);
        assert_eq!(summary["incomplete"], true);

        let rt = &summary["retrieval"];
        assert_eq!(rt["totals"]["calls"], 5);
        assert_eq!(rt["totals"]["succeeded"], 3);
        assert_eq!(rt["totals"]["failed"], 1);
        assert_eq!(rt["totals"]["timeout"], 1);
        assert_eq!(rt["totals"]["degraded"], 1);
        assert_eq!(rt["totals"]["input_tokens"], 90);
        assert_eq!(rt["totals"]["total_duration_ms"], 2490);
        assert_eq!(rt["totals"]["avg_duration_ms"], 498);
        assert_eq!(rt["totals"]["p95_duration_ms"], 2005);
        assert_eq!(rt["totals"]["max_duration_ms"], 2005);

        let by_purpose = rt["by_purpose"].as_array().unwrap();
        assert_eq!(by_purpose.len(), 2);
        assert_eq!(by_purpose[0]["purpose"], "embed");
        assert_eq!(by_purpose[0]["calls"], 3);
        assert_eq!(by_purpose[0]["succeeded"], 2);
        assert_eq!(by_purpose[0]["failed"], 1);
        assert_eq!(by_purpose[0]["timeout"], 0);
        assert_eq!(by_purpose[0]["degraded"], 0);
        assert_eq!(by_purpose[1]["purpose"], "rerank");
        assert_eq!(by_purpose[1]["calls"], 2);
        assert_eq!(by_purpose[1]["succeeded"], 1);
        assert_eq!(by_purpose[1]["timeout"], 1);
        assert_eq!(by_purpose[1]["degraded"], 1);

        let by_provider = rt["by_provider"].as_array().unwrap();
        assert_eq!(by_provider.len(), 4);
        assert_eq!(by_provider[0]["provider_source"], "custom");
        assert_eq!(by_provider[0]["model"], "custom-embed");
        assert_eq!(by_provider[1]["provider_source"], "default");
        assert_eq!(by_provider[1]["model"], "default-embed");

        let by_source = rt["by_source"].as_array().unwrap();
        assert_eq!(by_source.len(), 5);

        // 4. Verify per-bot monitor preserves existing totals/groups/trend/calls and adds scoped retrieval stats.
        let view = read
            .memory_statistics("fixture", Some("bot-a"), 7, &zone)
            .await
            .unwrap();
        assert_eq!(view["totals"]["calls"], 5);
        assert_eq!(view["totals"]["unknown_calls"], 2);
        assert_eq!(view["retrieval"]["totals"]["calls"], 2);
        assert_eq!(view["retrieval"]["totals"]["succeeded"], 1);
        assert_eq!(view["retrieval"]["totals"]["timeout"], 1);
        assert_eq!(view["retrieval"]["totals"]["degraded"], 1);
        assert_eq!(view["retrieval"]["totals"]["max_duration_ms"], 2005);

        let rerank_group = view["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["purpose"] == "rerank")
            .expect("rerank group");
        assert_eq!(rerank_group["calls"], 1);
        assert_eq!(rerank_group["timeout"], 1);
        assert_eq!(rerank_group["degraded"], 1);
        assert_eq!(rerank_group["max_duration_ms"], 2005);
        drop(read);
    })
    .await;
}

#[tokio::test]
async fn health_alerts_count_recall_timeouts_and_ignore_background_backfill_failures() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let at = now();

        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
             INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active');",
        )
        .await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // 10 failed/timed-out background backfill calls must NOT trigger recall alerts.
        for i in 0..10 {
            let status = if i % 2 == 0 { "failed" } else { "timeout" };
            tx.record_retrieval_usage(
                "fixture",
                "",
                "embed",
                "m",
                "default",
                "background",
                status,
                false,
                false,
                10,
                0,
                2000,
                at,
            )
            .await
            .unwrap();
        }
        // 4 recall embed calls (3 succeeded, 1 failed) -> below DEGRADED_MIN_CALLS (5).
        for status in ["succeeded", "succeeded", "succeeded", "failed"] {
            tx.record_retrieval_usage(
                "fixture",
                "b",
                "embed",
                "m",
                "custom",
                "recall",
                status,
                status != "succeeded",
                true,
                10,
                if status == "succeeded" { 10 } else { 0 },
                50,
                at,
            )
            .await
            .unwrap();
        }
        // Cancelled attempts neither reach the minimum sample size nor
        // dilute the failure ratio once the fifth completed call arrives.
        for _ in 0..6 {
            tx.record_retrieval_usage(
                "fixture", "b", "embed", "m", "custom", "find", "cancelled",
                true, true, 10, 0, 9000, at,
            ).await.unwrap();
        }
        let alerts = tx
            .memory_health_alerts("fixture", &Masks::default(), at)
            .await
            .unwrap();
        assert!(alerts.is_empty(), "unexpected alerts: {alerts:?}");

        // Add 1 timeout recall embed -> 5 total, 2 failed (1 timeout) => > 20% => alert with timeout note!
        tx.record_retrieval_usage(
            "fixture",
            "b",
            "embed",
            "m",
            "custom",
            "find",
            "timeout",
            true,
            true,
            10,
            0,
            2005,
            at,
        )
        .await
        .unwrap();

        // Also test backward-compatible record_recall_usage on rerank (3 succeeded, 2 failed).
        for status in ["succeeded", "succeeded", "succeeded", "failed", "failed"] {
            tx.record_recall_usage("fixture", "b", "rerank", "r", status, at)
                .await
                .unwrap();
        }
        let alerts = tx
            .memory_health_alerts("fixture", &Masks::default(), at)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let embed_alert = alerts
            .iter()
            .find(|a| a.key == "recall:embed")
            .expect("expected recall:embed alert");
        assert!(
            embed_alert.detail.contains("5 次查询向量请求中有 2 次失败（其中 1 次超时）"),
            "unexpected detail: {}",
            embed_alert.detail
        );
        let rerank_alert = alerts
            .iter()
            .find(|a| a.key == "recall:rerank")
            .expect("expected recall:rerank alert");
        assert!(
            rerank_alert.detail.contains("5 次重排请求中有 2 次失败，"),
            "unexpected detail: {}",
            rerank_alert.detail
        );
        assert!(!rerank_alert.detail.contains("超时"));
    })
    .await;
}

#[tokio::test]
async fn retrying_a_committed_batch_preserves_attempts_and_excludes_cancellations_from_rates() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let at = now();
        db.seed(
            &store, &ctx, &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
             INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active');",
        ).await;
        let row = |status: &'static str, request_id, duration_ms| RetrievalUsage {
            id: Uuid::new_v4(),
            request_id,
            bot: "b",
            purpose: "embed",
            model: "m",
            provider_source: "custom",
            call_source: "find",
            status,
            degraded: status != "succeeded",
            recall: true,
            reserved_tokens: 10,
            input_tokens: if status == "succeeded" { 9 } else { 0 },
            duration_ms,
            started_at: at,
        };
        let request = Uuid::new_v4();
        let rows = [
            row("succeeded", request, 10),
            row("succeeded", request, 10),
            row("timeout", Uuid::new_v4(), 100),
            row("cancelled", Uuid::new_v4(), 9000),
        ];
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.record_retrieval_usage_batch("fixture", &rows).await.unwrap();
            tx.commit().await.unwrap();
        }
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), count(DISTINCT task_id), count(*) FILTER (WHERE degraded)
             FROM app.assistant_usage WHERE wid = $1",
        )
        .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (4, 3, 1));
        let mut read = store.read(&ctx).await.unwrap();
        let zone = Zone::parse("UTC").unwrap();
        let view = read.memory_statistics("fixture", Some("b"), 7, &zone).await.unwrap();
        assert_eq!(view["calls"].as_array().unwrap().len(), 4);
        assert_eq!(view["totals"]["calls"], 3);
        assert_eq!(view["groups"][0]["calls"], 3);
        let retrieval = &view["retrieval"];
        for group in [
            &retrieval["totals"], &retrieval["by_purpose"][0],
            &retrieval["by_provider"][0], &retrieval["by_source"][0],
        ] {
            assert_eq!(group["calls"], 3);
            assert_eq!(group["cancelled"], 1);
            assert_eq!(group["degraded"], 1);
            assert_eq!(group["timeout"], 1);
            assert_eq!(group["failed"], 0);
            assert_eq!(group["input_tokens"], 18);
            assert_eq!(group["avg_duration_ms"], 40);
            assert_eq!(group["max_duration_ms"], 100);
        }
    }).await;
}
