use super::*;
use crate::{
    Store,
    postgres::{
        Outcome,
        fixture::{call, isolated},
    },
    test_support::workspace,
};
use std::sync::atomic::{AtomicI64, Ordering};

struct Fixture(AtomicI64);
fn facts() -> Call {
    Call {
        bot: "b".into(),
        tool: "device.exec".into(),
        args: json!({"action":"device.exec","deviceId":"dev"}),
        argument_hash: "a".repeat(64),
        policy: 1,
        resource: 4,
        live: true,
        device: true,
        local_snapshot: Some(4),
        local_active: Some(4),
        mismatch: false,
        remember_disabled: false,
    }
}
impl Runtime<PgWrite> for Fixture {
    fn lock_call<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Call> {
        Box::pin(async { Ok(facts()) })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        call: &'a str,
        d: &'a Decision<'a>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let key = EffectKey::new("device", call, "dev", 0)?;
            if d.allow {
                tx.consume_approval(
                    call,
                    &facts(),
                    Some(Effect {
                        wid: tx.context().wid(),
                        key,
                        kind: "device".into(),
                        payload_ref: call.to_string(),
                        due_ms: 1,
                    }),
                )
                .await?
            }
            Ok(())
        })
    }
    fn expired<'a>(&'a self, _: &'a mut PgWrite, call: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(call, "expired");
            Ok(())
        })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        action: &'static str,
        _: &'a str,
        details: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!details.to_string().contains("sensitive"));
            assert!(matches!(
                action,
                "approval.decide" | "approval.rule.revoke" | "auto-approval.settings"
            ));
            Ok(())
        })
    }
}
impl Reviewer<PgWrite> for Fixture {
    fn resolve<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> Pending<'a, Option<Model>> {
        Box::pin(async {
            Ok(Some(Model {
                connection_id: "c".into(),
                model: "m".into(),
                version: 1,
                context_window: 65536,
                max_output: 1024,
            }))
        })
    }
    fn current<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Review>> {
        Box::pin(async move {
            Ok(Some(Review {
                id: id.into(),
                source: "NexBot".into(),
                tool: "device.exec".into(),
                summary: facts().args.to_string(),
                detail: None,
                expires: if id.starts_with("expired:") {
                    1
                } else {
                    9007199254740991
                },
                origin: Origin::Bot {
                    hash: "a".repeat(64),
                    last_input: Some(self.0.load(Ordering::Relaxed)),
                    app_only: false,
                    authorization: core_domain::domains::models::ImageAuth::Channel,
                },
                context: if self.0.load(Ordering::Relaxed) == 42 {
                    json!({"input":"YWJjZA=="})
                } else {
                    json!({"bot":"b"})
                },
            }))
        })
    }
    fn apply_cli<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Review,
        _: &'a Verdict,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
const SEED: &str = include_str!("../../../../../fixtures/D09/approval-parents.sql");
#[tokio::test]
async fn click_race_revocation_expiry_and_interrupted_device() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        assert!(owner(&ctx).is_err());
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        assert!(db.other.write(&ctx, &f).await.is_err());
        db.seed(&store, &ctx, &f, SEED).await;
        let port = Fixture(AtomicI64::new(0));
        let hash = "a".repeat(64);
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let id = tx
            .propose_approval("call", &hash, 1)
            .await
            .expect("propose");
        tx.commit().await.expect("save");
        let click = async |via| {
            let d = Decision {
                id: &id,
                hash: &hash,
                session: "s",
                discuss: false,
                allow: true,
                remember: true,
                via,
            };
            let mut tx = store.write(&ctx, &f).await?;
            tx.decide_approval(&port, &d).await?;
            tx.commit().await?;
            Ok::<(), CoreError>(())
        };
        let (a, b) = tokio::join!(click(Via::Owner), click(Via::Channel));
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(click(Via::Owner).await.is_err());
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let rule = tx
            .approval_rule(&facts())
            .await
            .expect("match")
            .expect("rule");
        let mut stale = facts();
        stale.local_active = None;
        assert!(
            tx.approval_rule(&stale)
                .await
                .expect("device authorization revoked")
                .is_none()
        );
        tx.revoke_rule(&port, &rule, "b").await.expect("revoke");
        assert!(tx.approval_rule(&facts()).await.expect("absent").is_none());
        let cancelled = tx.propose_approval("cancel", &hash, 1).await.expect("card");
        assert!(tx.cancel_approval("cancel").await.expect("cancel"));
        assert!(
            tx.decide_approval(
                &port,
                &Decision {
                    id: &cancelled,
                    hash: &hash,
                    allow: true,
                    session: "s",
                    remember: false,
                    discuss: false,
                    via: Via::Owner
                }
            )
            .await
            .is_err()
        );
        let mut attempts = tx.claim_due("device", 5).await.expect("due");
        assert_eq!(attempts.len(), 1);
        let a = attempts.remove(0);
        tx.commit().await.expect("claim");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        tx.sending(&a).await.expect("sending");
        tx.commit().await.expect("sent");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        tx.finish(&a, Outcome::Unknown).await.expect("uncertain");
        tx.commit().await.expect("save");
        db.seed(&store,&ctx,&f,"INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
            VALUES(app.current_wid(),'late','expired','personal','local-owner',repeat('a',64),1,'pending',1,2)").await;
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let fresh = db.fresh_store().await;
        let f = ctx.claim(&fresh, &call()).await.expect("takeover");
        let mut tx = fresh.write(&ctx, &f).await.expect("write");
        assert_eq!(
            tx.interrupted_device("call", &a.key)
                .await
                .expect("explain")["outcome"],
            "interrupted"
        );
        assert!(
            tx.claim_due("device", 1)
                .await
                .expect("no retry")
                .is_empty()
        );
        assert!(
            tx.consume_approval(
                "call",
                &facts(),
                Some(Effect {
                    wid: db.wid,
                    key: a.key.clone(),
                    kind: "device".into(),
                    payload_ref: "call".into(),
                    due_ms: 1
                })
            )
            .await
            .is_err()
        );
        let d = Decision {
            id: "late",
            hash: &hash,
            session: "s",
            discuss: false,
            allow: true,
            remember: false,
            via: Via::Owner,
        };
        assert!(tx.decide_approval(&port, &d).await.is_err());
        tx.expire_approvals(&port).await.expect("expire");
        assert!(tx.pending_approvals().await.expect("list").is_empty());
        tx.commit().await.expect("finish");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn model_rechecks_input_watermark_and_consumes_once() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let key = VaultKey::from_root(&[42; 32], None).expect("key");
        let p = Fixture(AtomicI64::new(0));
        let auto = Auto {
            key: &key,
            runtime: &p,
            reviewer: &p,
        };
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let s = json!({"enabled":true,"script":"  test\r\nrules ","selection":null,"version":0});
        let settings = tx.save_approval_config(&auto, &s).await.expect("settings");
        assert_eq!(settings["script"], "test\nrules");
        assert!(tx.save_approval_config(&auto, &s).await.is_err());
        tx.commit().await.expect("saved");
        for changed in [true, false] {
            let mut tx = store.write(&ctx, &f).await.expect("write");
            let call_id = if changed { "changed" } else { "current" };
            let id = tx
                .propose_approval(call_id, &"a".repeat(64), 1)
                .await
                .expect("card");
            let r = p
                .current(&mut tx, "NexBot", &id)
                .await
                .expect("context")
                .expect("open");
            assert_eq!(
                tx.queue_review(&auto, &r).await.expect("queue"),
                Gate::Review
            );
            tx.commit().await.expect("save");
            let mut tx = store.write(&ctx, &f).await.expect("write");
            let a = tx.claim_due(REVIEW, 1).await.expect("claim").remove(0);
            tx.commit().await.expect("ack");
            let mut tx = store.write(&ctx, &f).await.expect("write");
            let job = tx
                .start_review(&auto, &a)
                .await
                .expect("send")
                .expect("prompt");
            tx.commit().await.expect("ack");
            if changed {
                p.0.fetch_add(1, Ordering::Relaxed);
            }
            let result = Completion {
                output: r#"{"decision":"allow","reason":"ok"}"#.into(),
                input: 2,
                output_tokens: 1,
                cache_read: 0,
                cache_write: 0,
            };
            let registration = ReviewResult {
                auto: &auto,
                attempt: &a,
                job: &job,
                response: Some(&result),
                prepared: None,
            };
            store
                .register_result(&ctx, &f, &registration)
                .await
                .expect("complete");
            store
                .register_result(&ctx, &f, &registration)
                .await
                .expect("same answer after lost commit");
            let different = Completion {
                input: 3,
                output: result.output.clone(),
                output_tokens: 1,
                cache_read: 0,
                cache_write: 0,
            };
            assert_eq!(
                store
                    .register_result(
                        &ctx,
                        &f,
                        &ReviewResult {
                            response: Some(&different),
                            ..registration
                        }
                    )
                    .await,
                Err(CoreError::Conflict)
            );
            let mut tx = store.write(&ctx, &f).await.expect("read result");
            let history = tx.approval_history(&key).await.expect("history");
            assert_eq!(
                history[0]["decision"],
                if changed { "ask" } else { "allow" }
            );
            assert!(tx.approval_rule(&facts()).await.expect("rule").is_none());
            tx.commit().await.expect("commit");
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn encoded_vault_material_never_leaves_the_outbox() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let key = VaultKey::from_root(&[42; 32], None).expect("key");
        let p = Fixture(AtomicI64::new(42));
        let auto = Auto {
            key: &key,
            runtime: &p,
            reviewer: &p,
        };
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let s = json!({"enabled":true,"script":"","selection":null,"version":0});
        tx.save_approval_config(&auto, &s).await.expect("config");
        let body = json!({"scene":"example","form":{"fields":[{"type":"password","label":"PIN","key":"p"}]},"values":{"p":"abcd"}});
        tx.vault_create(
            &key,
            &body,
            "user",
            &crate::domains::vault::Audit::app("user", None),
        )
        .await
        .expect("secret");
        let id = tx
            .propose_approval("sensitive", &"a".repeat(64), 1)
            .await
            .expect("card");
        let r = p
            .current(&mut tx, "NexBot", &id)
            .await
            .expect("context")
            .expect("open");
        tx.queue_review(&auto, &r).await.expect("queue");
        tx.commit().await.expect("saved");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let attempt = tx.claim_due(REVIEW, 1).await.expect("claim").remove(0);
        tx.commit().await.expect("claim");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        assert!(
            tx.start_review(&auto, &attempt)
                .await
                .expect("check")
                .is_none()
        );
        assert_eq!(
            tx.approval_hint(&key, "NexBot", &id)
                .await
                .expect("hint")
                .as_deref(),
            Some("包含敏感信息")
        );
        assert_eq!(tx.pending_approvals().await.expect("owner").len(), 1);
        tx.commit().await.expect("release");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sparse_approval_history_retains_the_last_hundred_requests() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        let key = VaultKey::from_root(&[42; 32], None).expect("key");
        let p = Fixture(AtomicI64::new(0));
        let auto = Auto {
            key: &key,
            runtime: &p,
            reviewer: &p,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        tx.save_approval_config(
            &auto,
            &json!({"enabled":true,"script":"","selection":null,"version":0}),
        )
        .await
        .expect("config");
        let body = key.encrypt("{}").expect("history");
        // Interleaved gaps simulate deleted history or numbers consumed by other workspaces.
        sqlx::query(
            "INSERT INTO app.auto_approval_log(wid,source,request_id,created_at,body)
            SELECT $1,'NexBot',n::text,1,$2 FROM generate_series(1,200) AS history(n) ORDER BY history.n",
        )
        .bind(db.wid)
        .bind(body)
        .execute(tx.connection())
        .await
        .expect("seed");
        sqlx::query("DELETE FROM app.auto_approval_log WHERE wid=$1 AND request_id::int%2=0")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("gaps");
        tx.commit().await.expect("save");
        let record = async |id: &str| {
            let mut tx = store.write(&ctx, &fence).await?;
            let r = p.current(&mut tx, "NexBot", id).await?.expect("context");
            assert!(matches!(tx.queue_review(&auto, &r).await?, Gate::Ask(_)));
            tx.commit().await
        };
        let (one, two) = tokio::join!(record("expired:a"), record("expired:b"));
        one.expect("first request");
        two.expect("second request");
        record("expired:a").await.expect("same request");
        let mut tx = store.write(&ctx, &fence).await.expect("read");
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT request_id FROM app.auto_approval_log WHERE wid=$1 ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(tx.connection())
        .await
        .expect("retained");
        assert_eq!(ids.len(), 100);
        assert_eq!(
            ids[..98],
            (5..200)
                .step_by(2)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
        );
        assert!(ids[98..].contains(&"expired:a".to_owned()));
        assert!(ids[98..].contains(&"expired:b".to_owned()));
        let history = tx.approval_history(&key).await.expect("history");
        assert_eq!(history.len(), 100);
        assert!(
            history
                .windows(2)
                .all(|rows| rows[0]["id"].as_i64() > rows[1]["id"].as_i64())
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn cancellation_wins_against_a_stale_approval_decision() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let port = Fixture(AtomicI64::new(0));
        let hash = "a".repeat(64);
        let mut tx = store.write(&ctx, &f).await.expect("setup");
        let id = tx
            .propose_approval("race", &hash, 1)
            .await
            .expect("propose");
        tx.commit().await.expect("proposed");
        let mut cancel = store.write(&ctx, &f).await.expect("cancel");
        let mut click = store.write(&ctx, &f).await.expect("owner");
        let d = Decision {
            id: &id,
            hash: &hash,
            session: "s",
            discuss: false,
            allow: true,
            remember: false,
            via: Via::Owner,
        };
        assert!(cancel.cancel_approval("race").await.expect("cancelled"));
        let mut waiting = std::pin::pin!(click.decide_approval(&port, &d));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(60), &mut waiting)
                .await
                .is_err()
        );
        cancel.commit().await.expect("commit");
        assert!(waiting.await.is_err());
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn latest_approval_uses_index_on_ten_thousand_rows() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        // The history below spans 500 distinct tool calls, with 20 cards per call.
        db.seed(&store, &ctx, &f, "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,
            conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,
            tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            SELECT wid,'call'||n,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                assistant_entry_id,'call'||n,tool_name,tool_version,target_kind,target_id,arguments_json,
                canonical_envelope,argument_hash,'rejected',created_at
            FROM app.tool_calls CROSS JOIN generate_series(0,499) AS n
            WHERE wid=app.current_wid() AND id='call'").await;
        for first in (1..=10000).step_by(500) {
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
            SELECT app.current_wid(),n::text,'call'||(n%500),'personal','local-owner',repeat('a',64),1,'expired',n,n+1
            FROM generate_series({first},{})n",first+499)).await;
            store.renew(&ctx, &f).await.expect("renew");
        }
        sqlx::query("ANALYZE app.approvals")
            .execute(&db.admin)
            .await
            .expect("stats");
        let mut tx = store.read(&ctx).await.expect("read");
        let plan: Vec<String> = sqlx::query_scalar(
            "EXPLAIN (COSTS OFF) SELECT id,argument_hash,bot_policy_version FROM app.approvals
            WHERE wid=$1 AND tool_call_id=$2 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",
        )
        .bind(db.wid)
        .bind("call1")
        .fetch_all(tx.connection())
        .await
        .expect("plan");
        println!("{plan:?}");
        assert!(plan.join(" ").contains("approval_call_latest"));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn failed_preparation_releases_only_its_claim_and_a_new_secret_invalidates_masks() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        let key = VaultKey::from_root(&[42; 32], None).expect("key");
        let p = Fixture(AtomicI64::new(0));
        let auto = Auto {
            key: &key,
            runtime: &p,
            reviewer: &p,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("settings");
        tx.save_approval_config(
            &auto,
            &json!({"enabled":true,"script":"","selection":null,"version":0}),
        )
        .await
        .expect("config");
        for name in ["busy", "invalid", "ok"] {
            let id = tx
                .propose_approval(name, &"a".repeat(64), 1)
                .await
                .expect("card");
            let review = p
                .current(&mut tx, "NexBot", &id)
                .await
                .expect("context")
                .expect("live");
            tx.queue_review(&auto, &review).await.expect("queue");
        }
        let attempts = tx.claim_due(REVIEW, 3).await.expect("claims");
        assert_eq!(attempts.len(), 3);
        tx.commit().await.expect("commit");
        let mut tx = store.write(&ctx, &fence).await.expect("release");
        tx.abandon_review_claim(&attempts[0], true)
            .await
            .expect("retry");
        tx.abandon_review_claim(&attempts[1], false)
            .await
            .expect("manual");
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT state FROM app.outbox WHERE wid=$1 AND kind=$2 ORDER BY state",
        )
        .bind(db.wid)
        .bind(REVIEW)
        .fetch_all(tx.connection())
        .await
        .expect("states");
        assert_eq!(states, ["cancelled", "claimed", "ready"]);
        let job = tx
            .start_review(&auto, &attempts[2])
            .await
            .expect("start")
            .expect("job");
        tx.commit().await.expect("started");
        let masks = store
            .read(&ctx)
            .await
            .expect("snapshot")
            .prepare_vault_masks(&key)
            .await
            .expect("prepare");
        let mut tx = store.write(&ctx, &fence).await.expect("insert");
        let body = json!({"scene":"new","form":{"fields":[{"type":"password","label":"PIN","key":"p"}]},"values":{"p":"newlyadded"}});
        tx.vault_create(
            &key,
            &body,
            "user",
            &crate::domains::vault::Audit::app("user", None),
        )
        .await
        .expect("secret");
        tx.commit().await.expect("added");
        let mut tx = store.write(&ctx, &fence).await.expect("answer");
        let result = Completion {
            output: r#"{"decision":"allow","reason":"newlyadded"}"#.into(),
            input: 1,
            output_tokens: 1,
            cache_read: 0,
            cache_write: 0,
        };
        tx.complete_prepared_review(&auto, &attempts[2], &job, Some(&result), Some(&masks))
            .await
            .expect("complete");
        let history = tx.approval_history(&key).await.expect("log");
        assert_eq!(history[0]["decision"], "ask");
        assert!(!json!(history).to_string().contains("newlyadded"));
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn concurrent_reviews_recount_the_last_automatic_slot() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let key = VaultKey::from_root(&[42; 32], None).unwrap();
        let p = Fixture(AtomicI64::new(0));
        let auto = Auto {
            key: &key,
            runtime: &p,
            reviewer: &p,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.save_approval_config(
            &auto,
            &json!({"enabled":true,"script":"","selection":null,"version":0}),
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.approval_reviews
             SELECT $1,n::text,'NexBot',n::text,'x'::bytea,1,1,9007199254740991
             FROM generate_series(1,11) AS existing(n)",
        )
        .bind(db.wid)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let queue = async |id: &str| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let r = p.current(&mut tx, "NexBot", id).await.unwrap().unwrap();
            let gate = tx.queue_review(&auto, &r).await.unwrap();
            tx.commit().await.unwrap();
            gate
        };
        let pair = tokio::join!(queue("one"), queue("two"));
        assert!(matches!(
            pair,
            (Gate::Review, Gate::Ask(_)) | (Gate::Ask(_), Gate::Review)
        ));
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.approval_reviews")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 12);
        let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind=$1")
            .bind(REVIEW)
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(queued, 1);
    })
    .await;
}
