use super::*;

const CONTINUE: &str = "/api/auth/email/continue";
const REGISTER: &str = "/api/auth/register";

fn form(email: &str) -> Value {
    json!({"email":email,"code":"123456","password":"synthetic","passwordConfirm":"synthetic","autoLogin":true})
}

fn peer_ip(octet: u8) -> Peer {
    Peer {
        ip: Some(IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 40, octet))),
        loopback: false,
        private: false,
    }
}

fn continue_req(mail: &str, octet: u8, token: &str) -> Request {
    let mut r = req(CONTINUE, token, Some(json!({"email":mail,"invite":123})));
    r.extensions_mut().insert(peer_ip(octet));
    r
}

#[tokio::test]
async fn continue_email_normalizes_branches_and_shares_the_login_budget() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        // Remote HTTP (426) and CSRF protections (cross-origin, cross-site, non-JSON -> 403).
        let mut insecure = continue_req("new@example.org", 1, "");
        // Exercise the real ingress. It derives the scheme from the trusted
        // host configuration and replaces any supplied origin extension.
        insecure
            .headers_mut()
            .insert(header::HOST, "localhost:8800".parse().unwrap());
        let (_, body) = run(&f.public, insecure, 426).await;
        assert_eq!(body["error"], "远程账号登录须使用 HTTPS Core 地址");

        let mut cross_origin = continue_req("new@example.org", 1, "");
        cross_origin
            .headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        run(&f.public, cross_origin, 403).await;

        let mut cross_site = continue_req("new@example.org", 1, "");
        cross_site
            .headers_mut()
            .insert("sec-fetch-site", "cross-site".parse().unwrap());
        run(&f.public, cross_site, 403).await;

        let mut non_json = continue_req("new@example.org", 1, "");
        non_json
            .headers_mut()
            .insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        run(&f.public, non_json, 403).await;

        // Invalid emails reject locally with 400 without touching upstream.
        for bad in ["", "malformed", "a\nb@example.org"] {
            let (_, v) = run(&f.public, continue_req(bad, 1, ""), 400).await;
            assert_eq!(v["error"], "请输入有效的邮箱地址");
        }
        assert_eq!(f.counts.email_continue.load(SeqCst), 0);
        assert_eq!(f.counts.register_code.load(SeqCst), 0);

        // Unregistered email routes to register via attested /v1/nexbot/email/continue.
        let (_, v) = run(&f.public, continue_req(" NEW@Example.Org ", 2, ""), 200).await;
        assert_eq!(
            v,
            json!({"status":"register","email":"new@example.org","resendAfterSeconds":60})
        );
        assert_eq!(
            f.counts.email_continue_attestations.lock().await.last(),
            Some(&(provider::EMAIL_CONTINUE.to_owned(), "10.0.40.2".to_owned()))
        );
        assert_eq!(f.counts.register_code.load(SeqCst), 0);

        // Existing email routes to login via attested /v1/nexbot/email/continue even though
        // /v1/nexbot/register/code returns 202 anti-enumeration (and sends no body-sig headers).
        let (_, v) = run(&f.public, continue_req(" TAKEN@Example.Org ", 2, ""), 200).await;
        assert_eq!(v, json!({"status":"login","email":"taken@example.org"}));
        assert_eq!(f.counts.register_code.load(SeqCst), 0);

        let mut existing_code = req(
            "/api/auth/register/code",
            "",
            Some(json!({"email":"taken@example.org"})),
        );
        existing_code.extensions_mut().insert(peer_ip(2));
        let (_, v) = run(&f.public, existing_code, 202).await;
        assert_eq!(v, json!({"status":"accepted"}));
        assert_eq!(f.counts.register_code.load(SeqCst), 1);

        // Graceful degradation ONLY for email_continue_unavailable cases.
        for mail in ["closed@example.org", "invited@example.org"] {
            let (_, v) = run(&f.public, continue_req(mail, 3, ""), 200).await;
            assert_eq!(v, json!({"status":"login","email":mail}));
        }
        for (status, code, mail) in [
            (403, "invite_required", "invite403@example.org"),
            (409, "invite_required", "invite409@example.org"),
        ] {
            *f.counts.email_continue_error.lock().await = Some((status, code.into()));
            let (_, v) = run(&f.public, continue_req(mail, 3, ""), 200).await;
            assert_eq!(v, json!({"status":"login","email":mail}));
        }
        *f.counts.email_continue_error.lock().await = None;

        f.counts.email_continue_404.store(true, SeqCst);
        let (_, v) = run(&f.public, continue_req("old@example.org", 3, ""), 200).await;
        assert_eq!(v, json!({"status":"login","email":"old@example.org"}));
        f.counts.email_continue_404.store(false, SeqCst);

        // Missing client IP -> no attestation headers -> 403 client_attestation_required -> login.
        let (_, v) = run(
            &f.public,
            req(CONTINUE, "", Some(json!({"email":"no-ip@example.org"}))),
            200,
        )
        .await;
        assert_eq!(v, json!({"status":"login","email":"no-ip@example.org"}));

        // Non-degrading upstream errors must propagate instead of falling back to login.
        *f.counts.email_continue_error.lock().await = Some((503, "email_unavailable".into()));
        let (_, v) = run(
            &f.public,
            continue_req("maildown@example.org", 4, ""),
            503,
        )
        .await;
        assert_eq!(
            v,
            json!({"error":"邮件暂时无法发送，请稍后重试","code":"identity_unavailable"})
        );

        *f.counts.email_continue_error.lock().await = Some((503, "service_busy".into()));
        let (_, v) = run(&f.public, continue_req("busy503@example.org", 4, ""), 503).await;
        assert_eq!(
            v,
            json!({"error":"用户中心暂时不可用，请稍后重试","code":"identity_unavailable"})
        );

        for (status, code) in [
            (403, "origin_rejected"),
            (409, "exists"),
            (500, "internal_error"),
            (500, "registration_unavailable"),
            (502, "bad_gateway"),
            (504, "gateway_timeout"),
        ] {
            *f.counts.email_continue_error.lock().await = Some((status, code.into()));
            let (_, v) = run(
                &f.public,
                continue_req(&format!("err{status}@example.org"), 4, ""),
                502,
            )
            .await;
            assert_eq!(v, json!({"error":"用户中心服务异常，请稍后重试"}));
        }

        for (status, code) in [
            (429, "registration_unavailable"),
            (429, "rate_limited"),
        ] {
            *f.counts.email_continue_error.lock().await = Some((status, code.into()));
            let (_, v) = run(
                &f.public,
                continue_req("limited@example.org", 4, ""),
                429,
            )
            .await;
            assert_eq!(v["error"], "验证码发送太频繁，请稍后再试");
        }
        *f.counts.email_continue_error.lock().await = None;

        // resendAfterSeconds bounds and malformed 2xx payload.
        for (raw, expected) in [
            (json!(120), 120),
            (json!(1), 1),
            (json!(600), 600),
            (json!(0), 60),
            (json!(-5), 60),
            (json!(601), 60),
            (json!(120.5), 60),
            (json!("invalid"), 60),
            (json!(null), 60),
            (json!(true), 60),
        ] {
            *f.counts.email_continue_response.lock().await =
                Some((202, json!({"status":"register","resendAfterSeconds":raw})));
            let (_, v) = run(&f.public, continue_req("bounds@example.org", 5, ""), 200).await;
            assert_eq!(
                v,
                json!({"status":"register","email":"bounds@example.org","resendAfterSeconds":expected})
            );
        }
        *f.counts.email_continue_response.lock().await =
            Some((200, json!({"status":"unexpected"})));
        let (_, v) = run(&f.public, continue_req("badshape@example.org", 5, ""), 502).await;
        assert_eq!(v, json!({"error":"用户中心返回了无效的邮箱验证结果"}));
        *f.counts.email_continue_response.lock().await = None;

        // SMS disabled check stays independent.
        let mut sms = req(
            "/api/auth/start",
            "",
            Some(json!({"method":"sms","account":"+1234567890"})),
        );
        sms.extensions_mut().insert(peer_ip(6));
        let (_, v) = run(&f.public, sms, 503).await;
        assert_eq!(v["error"], "手机号登录暂未开放");
        assert_eq!(f.counts.sms.load(SeqCst), 0);

        // Shared login rate-limit budget (20/min per IP across email/continue and register/code).
        for _ in 0..9 {
            run(&f.public, continue_req("taken@example.org", 7, ""), 200).await;
        }
        for _ in 0..11 {
            let mut r = req(
                "/api/auth/register/code",
                "",
                Some(json!({"email":"new@example.org"})),
            );
            r.extensions_mut().insert(peer_ip(7));
            run(&f.public, r, 202).await;
        }
        let (_, v) = run(&f.public, continue_req("new@example.org", 7, ""), 429).await;
        assert_eq!(v["error"], "请求过于频繁，请稍后再试");
    })
    .await
}

#[tokio::test]
async fn continue_email_without_secret_degrades_to_login() {
    isolated(|db| async move {
        let f = unattested_fixture(&db).await;
        let (_, v) = run(&f.public, continue_req("no-secret@example.org", 5, ""), 200).await;
        assert_eq!(v, json!({"status":"login","email":"no-secret@example.org"}));
        assert_eq!(f.counts.email_continue.load(SeqCst), 1);
        assert_eq!(f.counts.register_code.load(SeqCst), 0);
        assert!(f.counts.email_continue_attestations.lock().await.is_empty());
    })
    .await
}

#[tokio::test]
async fn continue_email_unreachable_upstream_does_not_degrade_to_login() {
    isolated(|db| async move {
        let mut f = fixture(&db).await;
        // Abort the upstream listener before any pooled keep-alive connection exists so
        // the attempt deterministically fails before transmission (not_dispatched -> 503).
        let issuer = f.servers.remove(0);
        issuer.abort();
        let _ = issuer.await;
        let (_, v) = run(&f.public, continue_req("offline@example.org", 6, ""), 503).await;
        assert_eq!(
            v,
            json!({"error":"用户中心暂时无法连接，请稍后重试","code":"identity_unavailable"})
        );
        let reference =
            f.g.bindings
                .index_key
                .routing_digest(provider::EMAIL_CONTINUE, "offline@example.org");
        let row: (String, Option<String>) = sqlx::query_as(
            "SELECT state,resolution FROM control.identity_effect WHERE kind=$1 AND ref=$2",
        )
        .bind(provider::EMAIL_CONTINUE)
        .bind(reference)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(row, ("failed".into(), Some("not_dispatched".into())));
    })
    .await
}

#[tokio::test]
async fn first_confirmation_uses_no_quota_even_for_the_same_name_and_a_full_window() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(&f.g.store,&f.g.ctx,&fence,&format!("INSERT INTO control.user_nickname_changes
            SELECT app.current_wid(),i::text,'local-owner','nick',{} FROM generate_series(1,3) AS i",now())).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.lock_owner().await.unwrap();
        tx.nickname_onboarding(Some("  Jane\n \tDoe  "))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (_, v) = run(&f.public, req("/api/user/profile", "synthetic", None), 200).await;
        assert_eq!(v["needsNickname"], true);
        assert_eq!(v["suggestedNickname"], "Jane Doe");
        assert_eq!(v["quota"]["remaining"], 0);
        let (_, status) = run(&f.public, req("/api/auth/status", "synthetic", None), 200).await;
        assert_eq!(status["account"]["needsNickname"], true);
        assert_eq!(status["account"]["suggestedNickname"], "Jane Doe");
        let rename = |name: &str| {
            req(
                "/api/user/nickname",
                "synthetic",
                Some(json!({"nickname":name})),
            )
        };
        let (_, updated) = run(&f.public, rename(v["nickname"].as_str().unwrap()), 200).await;
        assert_eq!(updated["version"], v["version"].as_i64().unwrap() + 1);
        assert_eq!(updated["quota"], v["quota"]);
        assert_eq!(updated["isCustom"], true);
        assert_eq!(updated["needsNickname"], false);
        assert!(updated.get("suggestedNickname").is_none());
        run(&f.public, rename("Next"), 429).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.lock_owner().await.unwrap();
        tx.nickname_onboarding(Some("ignored")).await.unwrap();
        tx.commit().await.unwrap();
        let row:(String,i64)=sqlx::query_as("SELECT value_json,version FROM control.user_preferences WHERE key='user.nickname.onboarding'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(row, (json!({"pending":false}).to_string(), 2));
        let audits:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_effect WHERE kind='user.nickname.update' AND state='done' AND ref::jsonb->>'onboarding'='true'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(audits, 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn primary_signup_marks_pending_until_the_first_edit_then_charges_normally() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (_, login) = run(
            &f.public,
            req(REGISTER, "", Some(form("name@example.org"))),
            201,
        )
        .await;
        let token = login["token"].as_str().unwrap();
        let (_, v) = run(&f.public, req("/api/user/profile", token, None), 200).await;
        assert_eq!(v["needsNickname"], true);
        assert!(v.get("suggestedNickname").is_none());
        for (name, used) in [("First", 0), ("Second", 1)] {
            let (_, v) = run(
                &f.public,
                req("/api/user/nickname", token, Some(json!({"nickname":name}))),
                200,
            )
            .await;
            assert_eq!(v["quota"]["used"], used);
            assert_eq!(v["needsNickname"], false);
        }
    })
    .await
}

#[test]
fn suggestions_discard_emails_placeholders_and_controls_and_count_unicode() {
    for raw in [
        "",
        " OWNER ",
        "NexorAI 用户",
        "a@example.org",
        "\u{0001}x@example.org",
    ] {
        assert!(suggested_nickname(raw).is_none());
    }
    assert_eq!(suggested_nickname(&"🌐".repeat(33)), Some("🌐".repeat(32)));
}

#[tokio::test]
async fn signup_ignores_invites_and_never_replays_an_uncertain_registration() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for confirm in [json!(null), json!("other"), json!(123)] {
            let mut data = form("name@example.org");
            data["passwordConfirm"] = confirm;
            let (_, v) = run(&f.public, req(REGISTER, "", Some(data)), 400).await;
            assert_eq!(v["error"], "两次输入的密码不一致");
        }
        assert_eq!(f.counts.registrations.load(SeqCst), 0);
        let mut data = form("name@example.org");
        data["displayName"] = json!("    ");
        data["invite"] = json!({"obsolete":true});
        data["autoLogin"] = json!("true");
        run(
            &f.public,
            req("/api/auth/register/code", "", Some(data.clone())),
            202,
        )
        .await;
        let (h, v) = run(&f.public, req(REGISTER, "", Some(data)), 201).await;
        assert_eq!(v, json!({"status":"registered"}));
        assert!(!h.contains_key("set-cookie"));
        let (_, v) = run(
            &f.public,
            req(REGISTER, "", Some(form("invited@example.org"))),
            503,
        )
        .await;
        assert_eq!(v["error"], "邮箱注册暂未开放");
        let (h, v) = run(
            &f.public,
            req(REGISTER, "", Some(form("lost@example.org"))),
            502,
        )
        .await;
        assert!(v["error"].as_str().unwrap().contains("请直接尝试登录"));
        assert!(!h.contains_key("set-cookie"));
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(f.counts.registrations.load(SeqCst), 3);
        assert_eq!(f.counts.status.load(SeqCst), 0);
        let reference =
            f.g.bindings
                .index_key
                .routing_digest(provider::REGISTER, "lost@example.org");
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT state,ref FROM control.identity_effect WHERE kind=$1 AND ref=$2",
        )
        .bind(provider::REGISTER)
        .bind(&reference)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(rows, vec![("unknown".into(), reference.clone())]);
        password_login(&f, "LOST@example.org", 200).await;
        let state: String = sqlx::query_scalar(
            "SELECT state FROM control.identity_effect WHERE kind=$1 AND ref=$2",
        )
        .bind(provider::REGISTER)
        .bind(reference)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, "closed");
        assert_eq!(f.counts.registrations.load(SeqCst), 3);
    })
    .await
}

#[tokio::test]
async fn refused_password_after_registration_does_not_request_revoke_without_a_cookie() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (h, v) = run(
            &f.public,
            req(REGISTER, "", Some(form("badpassword@example.org"))),
            201,
        )
        .await;
        assert_eq!(v, json!({"status":"registered","autoLoginFailed":true}));
        assert!(!h.contains_key("set-cookie"));
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        assert_eq!(f.counts.registrations.load(SeqCst), 1);
    })
    .await
}

#[tokio::test]
async fn timed_out_enrollment_revokes_registration_before_any_legacy_accept() {
    async fn scenario(db: Database) {
        let enrolls = Arc::new(AtomicUsize::new(0));
        let accepts = Arc::new(AtomicUsize::new(0));
        let enrolled = enrolls.clone();
        let accepted = accepts.clone();
        let node = Router::new()
            .route(
                "/internal/legacy/enroll",
                post(move || {
                    enrolled.fetch_add(1, SeqCst);
                    std::future::pending::<Json<Value>>()
                }),
            )
            .route(
                "/internal/legacy/accept",
                post(move || {
                    accepted.fetch_add(1, SeqCst);
                    async { Json(json!({})) }
                }),
            );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let mail = "new@example.org";
        let version = f.g.configuration().await.unwrap().version;
        let mut request = call();
        request.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let result =
            f.g.auto_login(
                &form(mail),
                mail,
                "synthetic",
                version,
                ClientRequest {
                    ip: None,
                    origin: &f.g.origin,
                },
                &request,
            )
            .await;
        assert!(matches!(result, Err(CoreError::UnknownEffect)));
        assert_eq!(enrolls.load(SeqCst), 1);
        assert_eq!(accepts.load(SeqCst), 0);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        delivery::edge_tick(&f, true).await;
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        let states = sqlx::query_as::<_,(String,String,Option<String>)>(
            "SELECT kind,state,resolution FROM control.identity_effect
             WHERE kind IN ('register_login','register_revoke','accept') OR starts_with(id,'grant_logout:')
             ORDER BY kind").fetch_all(&db.admin).await.unwrap();
        assert_eq!(
            states,
            vec![
                (
                    "register_login".into(),
                    "failed".into(),
                    Some("auto_login_failed".into())
                ),
                ("register_revoke".into(), "done".into(), None)
            ]
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn new_email_auto_login_enrolls_in_node_and_sets_a_secure_cookie() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        // Unauthenticated email/continue runs on primary even when an unrelated/child cookie is present.
        let (_, existing) = run(
            &f.public,
            continue_req("other@example.org", 8, "synthetic"),
            200,
        )
        .await;
        assert_eq!(
            existing,
            json!({"status":"login","email":"other@example.org"})
        );
        let (_, cont) = run(
            &f.public,
            continue_req(" NEW@Example.org ", 8, "synthetic"),
            200,
        )
        .await;
        assert_eq!(
            cont,
            json!({"status":"register","email":"new@example.org","resendAfterSeconds":60})
        );
        let mut data = form(" NEW@Example.org ");
        data["displayName"] = Value::Null;
        data["name"] = json!("  Auto device ");
        data["clientInstanceId"] = json!("F9876543-1234-4123-8123-123456789ABC");
        let (h, v) = run(&f.public, req(REGISTER, "", Some(data)), 201).await;
        assert_eq!(v["status"], "registered");
        assert_eq!(v["needsNickname"], true);
        assert_eq!(v["token"], "enrolled");
        assert_eq!(v["sessionId"], "new-client");
        let cookie = h["set-cookie"].to_str().unwrap();
        assert!(cookie.starts_with("nex=enrolled; HttpOnly; SameSite=Strict; Path=/; Max-Age="));
        assert!(cookie.ends_with("; Secure"));
        assert!(matches!(
            f.g.resolve_token("enrolled", false, &call()).await,
            Ok(Resolved::Old(_))
        ));
        assert!(
            !f.g.read()
                .await
                .unwrap()
                .identity_profile()
                .await
                .unwrap()
                .needs_nickname
        );
        assert_eq!(f.counts.logout.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn unconfirmed_auto_grant_is_cleaned_up_without_a_second_login() {
    async fn scenario(db: Database) {
        use axum::http::StatusCode;
        let granted = Arc::new(Mutex::new(None::<Value>));
        let pending = granted.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(body): Json<Value>| {
                let pending = pending.clone();
                let count = count.clone();
                async move {
                    let mut saved = pending.lock().await;
                    if body["cancel"] == true {
                        assert_eq!(saved.as_ref(), Some(&body["grantId"]));
                        if count.fetch_add(1, SeqCst) == 0 {
                            return Err(StatusCode::FORBIDDEN);
                        }
                        saved.take();
                        return Ok(Json(json!({"grantId":body["grantId"],"status":"revoked"})));
                    }
                    assert!(saved.is_none());
                    *saved = Some(body["grantId"].clone());
                    Err(StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let (h, body) = run(
            &f.public,
            req(REGISTER, "", Some(form("refused@example.org"))),
            201,
        )
        .await;
        assert_eq!(body, json!({"status":"registered","autoLoginFailed":true}));
        assert!(!h.contains_key("set-cookie"));
        let states = || async {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT count(*) FILTER(WHERE state='unknown'),
                count(*) FILTER(WHERE state='closed' AND resolution='grant_retired')
                FROM control.identity_effect WHERE kind IN ('accept','register_login')",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap()
        };
        delivery::edge_tick(&f, false).await;
        assert_eq!(states().await, (2, 0));
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        delivery::edge_tick(&f, true).await;
        assert_eq!(states().await, (0, 2));
        assert!(granted.lock().await.is_none());
        delivery::edge_tick(&f, false).await;
        assert_eq!(calls.load(SeqCst), 2);
        assert_eq!(f.counts.registrations.load(SeqCst), 1);
        assert_eq!(f.counts.password_exchanges.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn unconfirmed_auto_grant_needs_a_matching_cleanup_receipt_even_after_fresh_sign_in() {
    async fn scenario(db: Database) {
        let orphan = Arc::new(Mutex::new(None));
        let state = orphan.clone();
        let replies = Arc::new(AtomicUsize::new(0));
        let calls = replies.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(grant): Json<Value>| {
                let orphan = state.clone();
                let calls = calls.clone();
                async move {
                    if grant["cancel"] == true {
                        assert_eq!(orphan.lock().await.as_ref(), Some(&grant["grantId"]));
                        match calls.fetch_add(1, SeqCst) {
                            0 => return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE),
                            1 => {
                                return Ok(Json(
                                    json!({"grantId":Uuid::new_v4(),"status":"revoked"}),
                                ));
                            }
                            _ => {
                                orphan.lock().await.take();
                                return Ok(Json(
                                    json!({"grantId":grant["grantId"],"status":"revoked"}),
                                ));
                            }
                        }
                    }
                    if grant.get("options").is_some() {
                        *orphan.lock().await = Some(grant["grantId"].clone());
                        return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
                    }
                    Ok(Json(json!({
                        "coreId":"core", "protocol":"native-v1", "version":1,
                        "sessionId":"fresh", "token":"fresh-login", "expiresAt":now()+60000
                    })))
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let mail = "refused@example.org";
        let (h, body) = run(&f.public, req(REGISTER, "", Some(form(mail))), 201).await;
        assert_eq!(body, json!({"status":"registered","autoLoginFailed":true}));
        assert!(!h.contains_key("set-cookie"));
        let attempts = || async {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT count(*) FILTER(WHERE state='unknown'), count(*) FILTER(WHERE state='closed')
                 FROM control.identity_effect WHERE kind IN ('register_login','accept')",
            ).fetch_one(&db.admin).await.unwrap()
        };
        assert_eq!(attempts().await, (2, 0));
        assert_eq!(password_login(&f, mail, 200).await["token"], "fresh-login");
        for recover in [false, true] {
            delivery::edge_tick(&f, recover).await;
            assert_eq!(attempts().await, (2, 0));
            assert!(orphan.lock().await.is_some());
            assert_eq!(f.counts.logout.load(SeqCst), 0);
            let delayed:bool=sqlx::query_scalar("SELECT due_ms>updated_at FROM control.identity_effect WHERE kind='legacy_logout' AND state='ready'")
                .fetch_one(&db.admin).await.unwrap();
            assert!(delayed);
        }
        delivery::edge_tick(&f, true).await;
        assert_eq!(replies.load(SeqCst), 3);
        assert!(orphan.lock().await.is_none());
        assert_eq!(attempts().await, (0, 2));
        assert_eq!(f.counts.registrations.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        f.counts.logout_response.store(503, SeqCst);
        delivery::edge_tick(&f, false).await;
        delivery::edge_tick(&f, true).await;
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        let state: String = sqlx::query_scalar(
            "SELECT state FROM control.identity_effect WHERE kind='register_revoke'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, "unknown");
        assert!(alive(&f, "fresh-login").await);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn failed_directory_write_and_invalid_login_retire_exactly_the_undelivered_grant() {
    async fn scenario(db: Database) {
        let grants = Arc::new(Mutex::new(Vec::<Value>::new()));
        let issued = grants.clone();
        let node=Router::new().route("/internal/legacy/accept",post(move |Json(body):Json<Value>| {
            let issued=issued.clone();
            async move {
                let mut ids=issued.lock().await;
                if body["cancel"]==true {
                    assert_eq!(ids.pop(),Some(body["grantId"].clone()));
                    return Json(json!({"grantId":body["grantId"],"status":"revoked"}));
                }
                ids.push(body["grantId"].clone());
                let invalid = body["name"]=="invalid";
                Json(json!({"coreId":"core","protocol":"native-v1","version":if invalid{2}else{1},
                    "sessionId":"orphan","token":"never-delivered","expiresAt":now()+60000}))
            }
        }));
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        for (index, mode) in ["busy", "invalid"].into_iter().enumerate() {
            let mut data = form("refused@example.org");
            data["name"] = json!(mode);
            if mode == "busy" {
                inject(&f, 18);
            }
            let (h, body) = run(&f.public, req(REGISTER, "", Some(data)), 201).await;
            assert_eq!(body, json!({"status":"registered","autoLoginFailed":true}));
            assert!(!h.contains_key("set-cookie"));
            assert_eq!(grants.lock().await.len(), 1);
            assert!(!alive(&f, "never-delivered").await);
            delivery::edge_tick(&f, true).await;
            assert!(grants.lock().await.is_empty());
            delivery::edge_tick(&f, false).await;
            assert_eq!(f.counts.logout.load(SeqCst), index + 1);
        }
        let secrets:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_secrets WHERE id LIKE 'identity-session:grant:%'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(secrets, 0);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn lost_commit_response_keeps_the_delivered_grant_and_requires_onboarding_ack() {
    async fn scenario(db: Database) {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = calls.clone();
        let node=Router::new().route("/internal/legacy/accept",post(move |Json(body):Json<Value>| {
            let i=requests.fetch_add(1,SeqCst);
            async move {
                assert_eq!(body["options"]["isNewAccount"],true);
                let mut reply=json!({"coreId":"core","protocol":"native-v1","version":1,
                    "sessionId":format!("kept-{i}"),"token":format!("token-{i}"),"expiresAt":now()+60000});
                if i>0 {reply["needsNickname"]=json!(i==2);}
                Json(reply)
            }
        }));
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        for i in 0..3 {
            inject(&f, 19);
            let (h, body) = run(
                &f.public,
                req(REGISTER, "", Some(form("refused@example.org"))),
                201,
            )
            .await;
            assert!(h.contains_key("set-cookie"));
            assert_eq!(body["needsNickname"].as_bool(), (i == 2).then_some(true));
            assert_eq!(body["token"], format!("token-{i}"));
            delivery::edge_tick(&f, true).await;
            assert!(alive(&f, &format!("token-{i}")).await);
        }
        assert_eq!(calls.load(SeqCst), 3);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        let pending:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_effect WHERE kind='legacy_logout' AND state<>'closed'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(pending, 0);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn recovery_fences_a_late_accept_even_if_the_auto_login_future_was_dropped() {
    async fn scenario(db: Database) {
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = started.clone();
        let grant = Arc::new(Mutex::new(None));
        let offered = grant.clone();
        let node = Router::new().route(
            "/internal/legacy/accept",
            post(move |Json(body): Json<Value>| {
                let ready = ready.clone();
                let grant = offered.clone();
                async move {
                    if body["cancel"] == true {
                        assert_eq!(grant.lock().await.take(), Some(body["grantId"].clone()));
                        return Json(json!({"grantId":body["grantId"],"status":"absent"}));
                    }
                    *grant.lock().await = Some(body["grantId"].clone());
                    ready.notify_one();
                    std::future::pending().await
                }
            }),
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let mail = "refused@example.org";
        let form = form(mail);
        let request = call();
        let version = f.g.configuration().await.unwrap().version;
        {
            let login = f.g.auto_login(
                &form,
                mail,
                "synthetic",
                version,
                ClientRequest {
                    ip: None,
                    origin: &f.g.origin,
                },
                &request,
            );
            tokio::select! {
                _=started.notified()=>{},
                _=login=>panic!("N must be awaiting its response"),
            }
        }
        let id = grant.lock().await.clone().unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        assert!(tx.claim_identity_change().await.unwrap().is_none());
        tx.commit().await.unwrap();
        delivery::edge_tick(&f, true).await;
        assert!(grant.lock().await.is_none());
        let mut late = f.g.write(&call()).await.unwrap();
        assert_eq!(
            late.disarm_grant_cleanup(id.as_str().unwrap()).await,
            Err(CoreError::Conflict)
        );
        drop(late);
        delivery::edge_tick(&f, false).await;
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_effect WHERE resolution='grant_retired'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 2);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn unsuccessful_auto_login_revokes_even_before_verification_and_retains_unknown() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        for (mail, status) in [
            ("refused@example.org", 200),
            ("mismatch@example.org", 500),
            ("mismatch@example.org", 403),
        ] {
            f.counts.logout_response.store(status, SeqCst);
            let (h, v) = run(&f.public, req(REGISTER, "", Some(form(mail))), 201).await;
            assert_eq!(v, json!({"status":"registered","autoLoginFailed":true}));
            assert!(!h.contains_key("set-cookie"));
        }
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(f.counts.registrations.load(SeqCst), 3);
        assert_eq!(f.counts.logout.load(SeqCst), 3);
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT state FROM control.identity_effect WHERE kind='register_revoke' ORDER BY state",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(states, vec!["done", "failed", "unknown"]);
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET valid_until=1 WHERE kind='register_revoke'",
        )
        .await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        tx.commit().await.unwrap();
        let closed:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_effect WHERE kind='register_revoke' AND state='closed' AND resolution='session_expired'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(closed, 1);
        assert_eq!(f.counts.logout.load(SeqCst), 3);
    }
    isolated(scenario).await
}
