use super::*;
use std::time::Duration;

async fn browser(f: &Fixture, code: &str) -> (Value, String) {
    let (_, p) = run(
        &f.public,
        req(
            "/api/auth/start",
            "",
            Some(json!({"method":"browser","provider":"google"})),
        ),
        200,
    )
    .await;
    let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
    let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
    (p, format!("/api/auth/callback?state={state}&code={code}"))
}
fn poll(p: &Value) -> Request {
    req("/api/auth/poll", "", Some(p.clone()))
}
fn respond(p: &Value) -> Request {
    req("/api/auth/respond", "", Some(p.clone()))
}
const CODE: &str = "zyxwvutsrqponmlk";

async fn expect_closed_exchange(db: &Database, f: &Fixture, p: &Value, url: &str) {
    run(&f.public, req(url, "", None), 200).await;
    let (_, first) = run(&f.public, poll(p), 401).await;
    assert!(first["error"].as_str().unwrap().contains("重新登录"));
    let row: (String, Value) = sqlx::query_as(
        "SELECT status,challenge_json::jsonb FROM control.login_transactions WHERE id=$1",
    )
    .bind(p["transactionId"].as_str().unwrap())
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(row.0, "denied");
    assert_eq!(row.1["errorStatus"], 401);
    assert_eq!(row.1["errorMessage"], first["error"]);
    run(&f.public, req(url, "", None), 200).await;
    let (_, again) = run(&f.public, poll(p), 401).await;
    assert_eq!(again["error"], first["error"]);
    let attempts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM control.identity_effect WHERE kind=$1 AND ref=$2")
            .bind(provider::EXCHANGE)
            .bind(p["transactionId"].as_str().unwrap())
            .fetch_one(&db.admin)
            .await
            .unwrap();
    assert_eq!(attempts, 1);
}

#[tokio::test]
async fn failed_or_timed_out_exchange_ends_polling_without_redeeming_again() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for (index, code) in [
            "provider-error-503",
            "provider-error-502",
            "provider-error-429",
            "provider-timeout",
        ]
        .into_iter()
        .enumerate()
        {
            let (p, url) = browser(&f, code).await;
            expect_closed_exchange(&db, &f, &p, &url).await;
            assert_eq!(f.counts.exchange.load(SeqCst), index + 1);
        }
    })
    .await
}

#[tokio::test]
async fn unavailable_token_endpoint_is_terminal_even_before_dispatch() {
    isolated(|db| async move {
        let mut f = fixture(&db).await;
        let (p, url) = browser(&f, CODE).await;
        let provider = f.servers.remove(0);
        provider.abort();
        let _ = provider.await;
        expect_closed_exchange(&db, &f, &p, &url).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn persisted_retryable_or_missing_error_status_is_never_replayed_as_retryable() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, "provider-error-503").await;
        run(&f.public, req(&url, "", None), 200).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        for status in [400, 401, 403, 409, 410, 429, 503, 0] {
            let mut error = json!({"errorMessage":"验证失败"});
            if status != 0 {
                error["errorStatus"] = json!(status);
            }
            db.seed(&f.g.store,&f.g.ctx,&fence,&format!(
                "UPDATE control.login_transactions SET challenge_json='{error}' WHERE status='denied'"
            )).await;
            let expected = if matches!(status, 400 | 401 | 403 | 409 | 410) {
                status
            } else {
                401
            };
            let (_, v) = run(&f.public, poll(&p), expected).await;
            if status != expected {
                assert!(v["error"].as_str().unwrap().contains("重新登录"));
            }
        }
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn waiting_polls_do_not_lock_and_the_callback_waits_for_a_racing_holder() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, CODE).await;
        let held =
            f.g.exchange_lock(p["transactionId"].as_str().unwrap())
                .await
                .lock_owned()
                .await;
        let mut forged = p.clone();
        forged["bindingToken"] = json!("wrong-browser");
        run(&f.public, poll(&forged), 401).await;
        let (_, body) = run(&f.public, poll(&p), 202).await;
        assert_eq!(body["status"], "pending");
        let mut callback = Box::pin(run(&f.public, req(&url, "", None), 200));
        assert!(
            tokio::time::timeout(Duration::from_millis(90), &mut callback)
                .await
                .is_err()
        );
        drop(held);
        callback.await;
        run(&f.public, poll(&p), 200).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
    })
    .await
}

#[tokio::test]
async fn lost_or_mismatched_exchange_is_terminal_without_redeeming_again() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        for (index, mode) in ["lost", "binding", "version", "expired"]
            .into_iter()
            .enumerate()
        {
            let (mut p, url) = browser(&f, CODE).await;
            let id = p["transactionId"].as_str().unwrap().to_owned();
            inject(&f, 15);
            run(&f.public, req(&url, "", None), 503).await;
            match mode {
                "lost" => f.g.exchanged.lock().await.clear(),
                "expired" => f.g.exchanged.lock().await.get_mut(&id).unwrap().expires = now() - 1,
                _ => {
                    let change = if mode == "binding" {
                        p["bindingToken"] = json!("changed");
                        format!("client_binding_hash='{}'", hash("changed"))
                    } else {
                        "version=version+1".to_owned()
                    };
                    db.seed(
                        &f.g.store,
                        &f.g.ctx,
                        &fence,
                        &format!("UPDATE control.login_transactions SET {change} WHERE id='{id}'"),
                    )
                    .await;
                }
            }
            for _ in 0..2 {
                let (_, body) = run(&f.public, poll(&p), 409).await;
                assert_eq!(body["error"], "登录状态已中断，请重新登录");
            }
            run(&f.public, req(&url, "", None), 200).await;
            assert_eq!(f.counts.exchange.load(SeqCst), index + 1);
            assert!(f.g.exchanged.lock().await.is_empty());
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn temporary_status_failures_keep_the_session_until_verification_recovers() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, CODE).await;
        run(&f.public, req(&url, "", None), 200).await;
        for status in [503, 502, 429] {
            f.counts.session_response.store(status, SeqCst);
            run(&f.public, poll(&p), 503).await;
            let pending =
                f.g.read()
                    .await
                    .unwrap()
                    .pending_login(p["transactionId"].as_str(), None, &f.g.vault, None)
                    .await
                    .unwrap();
            assert!(pending.secret.upstream.is_some());
            assert_eq!(pending.version, 2);
            assert_eq!(f.counts.logout.load(SeqCst), 0);
        }
        run(&f.public, poll(&p), 200).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        for (index, (upstream, status)) in [(401, 401), (1, 409)].into_iter().enumerate() {
            let (p, url) = browser(&f, CODE).await;
            run(&f.public, req(&url, "", None), 200).await;
            f.counts.session_response.store(upstream, SeqCst);
            run(&f.public, poll(&p), status).await;
            run(&f.public, poll(&p), status).await;
            assert_eq!(f.counts.logout.load(SeqCst), index + 1);
        }
    })
    .await
}

#[tokio::test]
async fn cache_limit_precedes_exchange_and_expired_entries_are_removed_on_insert() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (first, url) = browser(&f, CODE).await;
        inject(&f, 15);
        run(&f.public, req(&url, "", None), 503).await;
        {
            let mut cache = f.g.exchanged.lock().await;
            let item = cache
                .get(first["transactionId"].as_str().unwrap())
                .unwrap()
                .clone();
            for n in 1..login::MAX_EXCHANGES {
                cache.insert(n.to_string(), item.clone());
            }
        }
        let (second, url) = browser(&f, CODE).await;
        run(&f.public, req(&url, "", None), 503).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.g.exchanged.lock().await.len(), login::MAX_EXCHANGES);
        f.g.exchanged.lock().await.get_mut("1").unwrap().expires = now() - 1;
        run(&f.public, req(&url, "", None), 200).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 2);
        assert!(!f.g.exchanged.lock().await.contains_key("1"));
        run(&f.public, poll(&second), 200).await;
        run(&f.public, poll(&first), 200).await;
    })
    .await
}

#[tokio::test]
async fn lost_commit_ack_reads_back_the_held_exchange_and_keeps_the_claimed_version() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, CODE).await;
        inject(&f, 16);
        run(&f.public, req(&url, "", None), 200).await;
        assert!(f.g.exchanged.lock().await.is_empty());
        let held =
            f.g.read()
                .await
                .unwrap()
                .pending_login(p["transactionId"].as_str(), None, &f.g.vault, None)
                .await
                .unwrap();
        assert_eq!((held.version, held.attempts), (2, 1));
        assert!(held.secret.upstream.is_some());
        run(&f.public, poll(&p), 200).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn saving_a_cached_exchange_does_not_move_the_pending_version_backwards() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, CODE).await;
        let id = p["transactionId"].as_str().unwrap();
        inject(&f, 15);
        run(&f.public, req(&url, "", None), 503).await;
        let _guard = f.g.exchange_lock(id).await.lock_owned().await;
        let mut claimed =
            f.g.read()
                .await
                .unwrap()
                .pending_login(Some(id), None, &f.g.vault, None)
                .await
                .unwrap();
        let version = claimed.version;
        assert_eq!(version, 2);
        f.g.save_exchange(&mut claimed, provider::EXCHANGE, &call())
            .await
            .unwrap();
        let stored =
            f.g.read()
                .await
                .unwrap()
                .pending_login(Some(id), None, &f.g.vault, None)
                .await
                .unwrap();
        assert_eq!(claimed.version, version);
        assert_eq!(stored.version, version);
    })
    .await
}

#[tokio::test]
async fn sms_and_apple_reuse_successful_credential_exchanges_when_storage_is_busy() {
    isolated(|db| async move {
        let f = sms_fixture(&db).await;
        f.counts.apple_enabled.store(true, SeqCst);
        let (_, mut sms) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"sms","account":"+1234567890"})),
            ),
            200,
        )
        .await;
        sms["code"] = json!("123456");
        f.counts.resume.notify_one();
        inject(&f, 15);
        run(&f.public, respond(&sms), 503).await;
        let (_, choice) = run(&f.public, respond(&sms), 200).await;
        assert_eq!(choice["status"], "choose_account");
        assert_eq!(f.counts.code.load(SeqCst), 1);
        let (_, mut apple) = run(
            &f.public,
            req("/api/auth/start", "", Some(json!({"method":"apple"}))),
            200,
        )
        .await;
        apple["identityToken"] = json!("a.b.c");
        inject(&f, 10);
        run(&f.public, respond(&apple), 503).await;
        run(&f.public, respond(&apple), 200).await;
        assert_eq!(f.counts.apple_exchanges.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn choice_and_password_retry_only_the_local_issue_after_busy() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (p, url) = browser(&f, "choose-account-1234").await;
        run(&f.public, req(&url, "", None), 200).await;
        let (_, mut choice) = run(&f.public, poll(&p), 200).await;
        assert_eq!(choice["status"], "choose_account");
        choice["choice"] = json!("register");
        f.counts.resume.notify_one();
        inject(&f, 15);
        run(&f.public, respond(&choice), 503).await;
        inject(&f, 10);
        run(&f.public, respond(&choice), 503).await;
        let mut changed = choice.clone();
        changed["choice"] = json!("link");
        changed["email"] = json!("other@example.org");
        changed["password"] = json!("fixture");
        run(&f.public, respond(&changed), 401).await;
        run(&f.public, respond(&choice), 200).await;
        run(&f.public, respond(&choice), 401).await;
        let (_, mut password) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"account":"one@example.org"})),
            ),
            200,
        )
        .await;
        password["password"] = json!("fixture");
        inject(&f, 10);
        run(&f.public, respond(&password), 503).await;
        run(&f.public, respond(&password), 200).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.password_exchanges.load(SeqCst), 1);
        assert_eq!(f.counts.choice.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn interactive_legacy_grant_is_retired_only_after_denial_or_expiry() {
    async fn scenario(db: Database) {
        use axum::http::StatusCode;
        let held = Arc::new(Mutex::new(None::<Value>));
        let pending = held.clone();
        let cancels = Arc::new(AtomicUsize::new(0));
        let received = cancels.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(body): Json<Value>| {
                let pending = pending.clone();
                let received = received.clone();
                async move {
                    let mut saved = pending.lock().await;
                    if body["cancel"] == true {
                        assert_eq!(saved.take().unwrap()["grantId"], body["grantId"]);
                        received.fetch_add(1, SeqCst);
                        return Ok(Json(json!({"grantId":body["grantId"],"status":"revoked"})));
                    }
                    if let Some(previous) = saved.as_ref() {
                        assert_eq!(previous, &body);
                        return Err(StatusCode::FORBIDDEN);
                    }
                    *saved = Some(body);
                    Err(StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        for (index, ending) in ["forbidden", "expired", "unauthorized", "closed"]
            .into_iter()
            .enumerate()
        {
            let (p, url) = browser(&f, "old-account-12345").await;
            run(&f.public, req(&url, "", None), 200).await;
            run(&f.public, poll(&p), 503).await;
            delivery::edge_tick(&f, true).await;
            assert_eq!(cancels.load(SeqCst), index);
            assert_eq!(
                held.lock().await.as_ref().unwrap()["grantId"],
                p["transactionId"]
            );
            match ending {
                "closed" => {
                    let mut tx = f.g.write(&call()).await.unwrap();
                    tx.close_login(p["transactionId"].as_str().unwrap())
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                }
                "expired" => {
                    db.seed(&f.g.store,&f.g.ctx,&fence,
                        "UPDATE control.login_transactions SET created_at=1,expires_at=2 WHERE status='pending'").await;
                    run(&f.public, poll(&p), 410).await;
                }
                "unauthorized" => {
                    f.counts.session_response.store(401, SeqCst);
                    run(&f.public, poll(&p), 401).await;
                }
                _ => {
                    for _ in 0..2 {
                        run(&f.public, poll(&p), 403).await;
                    }
                }
            }
            assert_eq!(f.counts.logout.load(SeqCst), index);
            delivery::edge_tick(&f, false).await;
            assert_eq!(cancels.load(SeqCst), index + 1);
            assert_eq!(f.counts.logout.load(SeqCst), index);
            delivery::edge_tick(&f, true).await;
            assert_eq!(f.counts.logout.load(SeqCst), index + 1);
            assert!(held.lock().await.is_none());
            let unresolved: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.identity_effect WHERE kind='accept'
                 AND (state IN ('unknown','sending') OR resolution='login_closed')",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(unresolved, 0);
        }
        assert_eq!(f.counts.exchange.load(SeqCst), 4);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn recovery_alone_retires_a_grant_left_paused_after_the_login_ended() {
    async fn scenario(db: Database) {
        let held = Arc::new(Mutex::new(None));
        let saved = held.clone();
        let cancels = Arc::new(AtomicUsize::new(0));
        let calls = cancels.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(body): Json<Value>| {
                let saved = saved.clone();
                let calls = calls.clone();
                async move {
                    let mut grant = saved.lock().await;
                    if body["cancel"] == true {
                        assert_eq!(grant.take(), Some(body["grantId"].clone()));
                        calls.fetch_add(1, SeqCst);
                        return Ok(Json(json!({"grantId":body["grantId"],"status":"revoked"})));
                    }
                    assert!(grant.replace(body["grantId"].clone()).is_none());
                    Err(axum::http::StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let (p, url) = browser(&f, "old-account-12345").await;
        run(&f.public, req(&url, "", None), 200).await;
        run(&f.public, poll(&p), 503).await;
        let id = p["transactionId"].as_str().unwrap();
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        // The pre-fix expiry writer committed without seeing the reservation.
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.login_transactions SET status='expired',secret_ref=NULL,
             created_at=1,expires_at=2 WHERE status='pending'",
        )
        .await;
        delivery::edge_tick(&f, false).await;
        assert_eq!(cancels.load(SeqCst), 0);
        assert!(
            f.g.read()
                .await
                .unwrap()
                .matches_pending_grant(id, *f.g.network.legacy.iter().next().unwrap())
                .await
                .unwrap()
        );
        let mut legacy = f.g.write(&call()).await.unwrap();
        legacy.queue_identity("expire_login", id).await.unwrap();
        legacy.commit().await.unwrap();
        delivery::edge_tick(&f, true).await;
        assert!(held.lock().await.is_none());
        assert_eq!(cancels.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        delivery::edge_tick(&f, false).await;
        delivery::edge_tick(&f, true).await;
        assert_eq!(cancels.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        let residual: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_secrets
            WHERE id IN ('identity-login:'||$1,'identity-session:grant:'||$1)",
        )
        .bind(id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(residual, 0);
        let effects = sqlx::query_as::<_, (String, String, Option<String>)>(
            "SELECT kind,state,resolution FROM control.identity_effect
             WHERE ref=$1 AND kind IN ('accept','expire_login','register_revoke') ORDER BY kind",
        )
        .bind(id)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            effects,
            vec![
                (
                    "accept".into(),
                    "closed".into(),
                    Some("grant_retired".into())
                ),
                (
                    "expire_login".into(),
                    "closed".into(),
                    Some("grant_cleanup".into())
                ),
                ("register_revoke".into(), "done".into(), None)
            ]
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn abandoned_password_grant_waits_for_the_frozen_target_before_revoking_once() {
    async fn scenario(db: Database) {
        let held = Arc::new(Mutex::new(None));
        let pending = held.clone();
        let cancels = Arc::new(AtomicUsize::new(0));
        let received = cancels.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(body): Json<Value>| {
                let pending = pending.clone();
                let received = received.clone();
                async move {
                    let mut saved = pending.lock().await;
                    if body["cancel"] == true {
                        assert_eq!(saved.as_ref(), Some(&body["grantId"]));
                        if received.fetch_add(1, SeqCst) == 0 {
                            return Ok(Json(json!({"grantId":Uuid::new_v4(),"status":"absent"})));
                        }
                        saved.take();
                        return Ok(Json(json!({"grantId":body["grantId"],"status":"absent"})));
                    }
                    assert!(saved.replace(body["grantId"].clone()).is_none());
                    Err(axum::http::StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let (_, mut p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"account":"refused@example.org"})),
            ),
            200,
        )
        .await;
        p["password"] = json!("fixture");
        run(&f.public, respond(&p), 503).await;
        let grant = p["transactionId"].as_str().unwrap();
        let target = *f.g.network.legacy.iter().next().unwrap();
        {
            let mut tx = f.g.read().await.unwrap();
            assert!(tx.matches_pending_grant(grant, target).await.unwrap());
            assert!(
                !tx.matches_pending_grant(grant, Uuid::new_v4())
                    .await
                    .unwrap()
            );
        }
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_provider SET version=version+1",
        )
        .await;
        run(&f.public, respond(&p), 409).await;
        delivery::edge_tick(&f, false).await;
        assert_eq!(cancels.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        let attempts = || async {
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT kind,state,resolution FROM control.identity_effect
                 WHERE ref=$1 AND kind IN ('accept','register_revoke') ORDER BY kind",
            )
            .bind(grant)
            .fetch_all(&db.admin)
            .await
            .unwrap()
        };
        assert_eq!(
            attempts().await,
            vec![("accept".into(), "unknown".into(), None)]
        );
        delivery::edge_tick(&f, true).await;
        assert!(held.lock().await.is_none());
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        // An inconclusive upstream receipt must outlive the closed challenge.
        f.counts.logout_response.store(503, SeqCst);
        delivery::edge_tick(&f, false).await;
        delivery::edge_tick(&f, true).await;
        assert_eq!(cancels.load(SeqCst), 2);
        assert_eq!(f.counts.password_exchanges.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        assert_eq!(
            attempts().await,
            vec![
                (
                    "accept".into(),
                    "closed".into(),
                    Some("grant_retired".into())
                ),
                ("register_revoke".into(), "unknown".into(), None)
            ]
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn ambiguous_legacy_accept_reuses_the_identical_grant_and_never_revokes() {
    async fn scenario(db: Database) {
        let grants = Arc::new(Mutex::new(HashMap::<String, (Value, Value)>::new()));
        let receipts = grants.clone();
        let interrupted = call();
        let cancel = interrupted.cancel.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(data): Json<Value>| {
                let receipts = receipts.clone();
                let cancel = cancel.clone();
                async move {
                    let id = data["grantId"].as_str().unwrap().to_owned();
                    let mut saved = receipts.lock().await;
                    let first = saved.is_empty();
                    let row = saved.entry(id).or_insert_with(|| {
                        let login = json!({
                            "coreId": "core", "protocol": "native-v1", "version": 1,
                            "sessionId": "legacy-session", "token": "legacy-result",
                            "expiresAt": now() + 60000
                        });
                        (data.clone(), login)
                    });
                    assert_eq!(row.0, data);
                    let login = row.1.clone();
                    drop(saved);
                    if first {
                        // N has committed. Disconnect before G can receive the reply.
                        cancel.cancel();
                        return std::future::pending().await;
                    }
                    Json(login)
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let (p, url) = browser(&f, "old-account-12345").await;
        run(&f.public, req(&url, "", None), 200).await;
        let result =
            f.g.login(
                "/api/auth/poll",
                p.clone(),
                f.g.configuration().await.unwrap(),
                ClientRequest {
                    ip: None,
                    origin: &f.g.origin,
                },
                None,
                &interrupted,
            )
            .await;
        assert!(matches!(result, Err(CoreError::Busy)));
        assert!(interrupted.cancel.is_cancelled());
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        let attempts = || async {
            sqlx::query_as::<_, (i64, i64, i64)>(
                "SELECT count(*) FILTER(WHERE state IN ('sending','unknown')),
                        count(*) FILTER(WHERE state='closed' AND resolution='grant_confirmed'),
                        count(*) FILTER(WHERE state='done')
                 FROM control.identity_effect WHERE kind='accept'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap()
        };
        assert_eq!(attempts().await, (1, 0, 0));
        // The profile changes while retrying. A busy directory write and
        // a lost COMMIT reply must still use the exact original grant.
        f.counts.public_account.store(true, SeqCst);
        inject(&f, 18);
        run(&f.public, poll(&p), 503).await;
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        assert_eq!(attempts().await, (2, 0, 0));
        inject(&f, 19);
        let (_, login) = run(&f.public, poll(&p), 200).await;
        assert_eq!(login["token"], "legacy-result");
        assert_eq!(grants.lock().await.len(), 1);
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        assert!(alive(&f, "legacy-result").await);
        assert_eq!(attempts().await, (0, 2, 1));
        delivery::edge_tick(&f, true).await;
        assert!(alive(&f, "legacy-result").await);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        let receipt: String = sqlx::query_scalar(
            "SELECT resolution FROM control.identity_effect WHERE id='grant_logout:'||$1",
        )
        .bind(p["transactionId"].as_str().unwrap())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(receipt, "grant_delivered");
    }
    isolated(scenario).await
}
