use super::*;
use std::time::Duration;

pub(super) async fn seed_tasks(tx: &mut PgWrite) {
    sqlx::query(
        "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
         VALUES(app.current_wid(),'conv','bot','fixture','open'),
               (app.current_wid(),'other','bot','fixture','open')",
    )
    .execute(tx.connection())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
         VALUES(app.current_wid(),'task','bot','fixture','conv','running',1,100),
               (app.current_wid(),'second','bot','fixture','other','running',1,100)",
    )
    .execute(tx.connection())
    .await
    .unwrap();
}

pub(super) async fn seed_calls(tx: &mut PgWrite, task: &str, ids: &[&str]) {
    sqlx::query("INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
        runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
        SELECT wid,'run-'||id,id,workspace_id,owner_user_id,conversation_id,bot_id,
            'runtime',1,'worker','connection',1,'model','active',1
        FROM app.tasks WHERE wid=app.current_wid() AND id=$1")
        .bind(task).execute(tx.connection()).await.unwrap();
    sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
        runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,
        arguments_json,canonical_envelope,argument_hash,status,created_at)
        SELECT wid,cid,task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'entry',cid,
            CASE WHEN cid='save' THEN 'sticker.save' ELSE 'connector.call' END,'1','connector','connector',
            '{\"tool\":\"feishu_read\"}','{}',repeat('a',64),'executing',1
        FROM app.task_runs CROSS JOIN unnest($2::text[]) AS calls(cid)
        WHERE wid=app.current_wid() AND task_id=$1")
        .bind(task).bind(ids).execute(tx.connection()).await.unwrap();
}

#[tokio::test]
async fn unrelated_calls_progress_and_a_late_or_missing_call_cannot_write() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut seed = store.write(&ctx, &f).await.unwrap();
        seed_tasks(&mut seed).await;
        seed_calls(&mut seed, "task", &["first", "scrub", "gone", "late"]).await;
        seed_calls(&mut seed, "second", &["other", "retire"]).await;
        seed.commit().await.unwrap();

        let mut a = store.write(&ctx, &f).await.unwrap();
        let mut b = store.write(&ctx, &f).await.unwrap();
        let body = json!({"private":"fixture"});
        a.feishu_save_result("first", "digest", &body)
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            b.feishu_save_result("other", "digest", &body),
        )
        .await
        .expect("independent calls must not wait for the first commit")
        .unwrap();
        b.commit().await.unwrap();
        a.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.feishu_tool_result("first", "digest").await.unwrap(),
            Some(body.clone())
        );
        tx.feishu_save_result("first", "digest", &body)
            .await
            .unwrap();
        assert_eq!(
            tx.feishu_save_result("first", "wrong", &body).await,
            Err(CoreError::InputMismatch)
        );
        tx.feishu_save_result("scrub", "digest", &body)
            .await
            .unwrap();
        tx.feishu_save_result("gone", "digest", &body)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',retention_stage=2
             WHERE id='scrub'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query("DELETE FROM app.tool_calls WHERE id='gone'")
            .execute(tx.connection())
            .await
            .unwrap();
        for id in ["gone", "scrub"] {
            tx.feishu_save_result(id, "digest", &body).await.unwrap();
        }
        let absent:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.feishu_tool_results WHERE call_id IN ('gone','scrub'))")
            .fetch_one(tx.connection()).await.unwrap();
        assert!(absent);
        sqlx::query(
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'task')",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        for call in ["first", "scrub", "gone", "late", "never-existed"] {
            tx.feishu_save_result(call, "digest", &body).await.unwrap();
        }
        let ids: Vec<String> = sqlx::query_scalar("SELECT call_id FROM app.feishu_tool_results")
            .fetch_all(tx.connection())
            .await
            .unwrap();
        assert_eq!(ids, ["other"]);
        sqlx::query("UPDATE app.bots SET status='archived' WHERE id='bot'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.feishu_save_result("retire", "digest", &body)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_tool_results")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 0);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn revoke_and_write_overlap_in_either_order() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut seed = store.write(&ctx, &f).await.unwrap();
        seed_tasks(&mut seed).await;
        seed_calls(&mut seed, "task", &["a"]).await;
        seed_calls(&mut seed, "second", &["b"]).await;
        seed.commit().await.unwrap();
        for (task, key, forget_first) in [("task", "a", true), ("second", "b", false)] {
            let mut first = store.write(&ctx, &f).await.unwrap();
            let mut second = store.write(&ctx, &f).await.unwrap();
            async fn change(tx: &mut PgWrite, task: &str, key: &str, forget: bool) {
                if forget {
                    sqlx::query("INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),$1)")
                        .bind(task).execute(tx.connection()).await.unwrap();
                } else {
                    tx.feishu_save_result(key, "digest", &json!({"ok":true}))
                        .await
                        .unwrap();
                }
            }
            change(&mut first, task, key, forget_first).await;
            tokio::join!(
                async {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    first.commit().await.unwrap();
                },
                async {
                    change(&mut second, task, key, !forget_first).await;
                    second.commit().await.unwrap();
                }
            );
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_tool_results")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn independent_stickers_ignore_old_quota_and_settings_use_the_initial_version_once() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.feishu_stickers(wid,id,name,content_hash,created_at,updated_at)
            SELECT app.current_wid(),'s'||i,'sticker','digest'||i,1,1 FROM generate_series(1,201) i").await;
        let mut settings = store.write(&ctx, &f).await.unwrap();
        let patch = json!({"version":1,"config":{"banterEnabled":false}});
        assert_eq!(
            settings.save_feishu_defaults(&patch, false).await.unwrap()["version"],
            2
        );
        let input = json!({"name":"one","data":"iVBORw0KGgo="});
        let mut writer = store.write(&ctx, &f).await.unwrap();
        let saved = tokio::time::timeout(
            Duration::from_secs(1),
            writer.feishu_sticker("create", &input),
        )
        .await
        .expect("sticker must not wait for defaults")
        .unwrap();
        assert_eq!(saved["created"], true);
        settings.commit().await.unwrap();
        let mut concurrent = store.write(&ctx, &f).await.unwrap();
        let ((), again) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                writer.commit().await.unwrap();
            },
            concurrent.feishu_sticker("create", &input)
        );
        let again = again.unwrap();
        assert_eq!(again["created"], false);
        assert_eq!(saved["sticker"]["id"], again["sticker"]["id"]);
        assert!(
            concurrent
                .save_feishu_defaults(&patch, false)
                .await
                .is_err()
        );
        let updated = concurrent
            .save_feishu_defaults(&json!({"config":{"shortAckMaxLen":2}}), false)
            .await
            .unwrap();
        assert_eq!(updated["version"], 3);
        assert_eq!(updated["config"]["banterEnabled"], false);
        concurrent.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn superseded_transfers_cannot_publish_or_lose_pending_deletions() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let input = json!({"name":"old","data":"iVBORw0KGgo="});
        let first = tx.feishu_sticker("create", &input).await.unwrap();
        let id = value(&first["sticker"]["id"]);
        let digest = PreparedSticker::parse(&input).unwrap().digest().to_owned();
        let old = tx
            .claim_feishu_transfer(id.into(), "first.enc", 0)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tx.claim_feishu_transfer(id.into(), "other.enc", 1)
                .await
                .unwrap()
                .is_none()
        );
        let current = tx
            .claim_feishu_transfer(id.into(), "other.enc", 300000)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old.key, current.key);
        assert!(!tx.publish_feishu_image(&old, &digest).await.unwrap());
        assert!(
            !tx.publish_feishu_image(&current, &"a".repeat(64))
                .await
                .unwrap()
        );
        assert!(matches!(
            tx.feishu_image(id).await.unwrap().0,
            FeishuImage::Local(_)
        ));
        tx.feishu_sticker("delete", &json!({"id":id}))
            .await
            .unwrap();
        assert!(!tx.publish_feishu_image(&current, &digest).await.unwrap());
        assert!(!tx.claim_feishu_deletion(&old.key, 300001).await.unwrap());
        let second = tx.feishu_sticker("create", &input).await.unwrap();
        assert_ne!(second["sticker"]["id"], first["sticker"]["id"]);
        assert!(tx.claim_feishu_deletion(&old.key, 600000).await.unwrap());
        tx.finish_feishu_deletion(&old.key, 600000).await.unwrap();
        assert!(matches!(
            tx.feishu_image(value(&second["sticker"]["id"]))
                .await
                .unwrap()
                .0,
            FeishuImage::Local(_)
        ));
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}
