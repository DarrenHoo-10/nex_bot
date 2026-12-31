//! A static action and a same-named ID can use different methods and grants.
use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::MatchedPath,
    http::{Method, Request, StatusCode, request::Parts},
    routing::get,
};
use core_store::postgres::fixture::{Database, isolated};
use http::{LegacyPath, Route, Timeout};
use tower::ServiceExt;

struct Expected(Uuid);
impl http::RequestAuth for Expected {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        _: &'a Call,
    ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            if parts
                .headers
                .get("fixture-template")
                .and_then(|h| h.to_str().ok())
                != Some(route.0)
            {
                return Err(CoreError::Unauthorized);
            }
            Ok(core_store::test_support::workspace(self.0, 1).0)
        })
    }
}

async fn state(db: &Database) -> http::AppState {
    http::AppState::new(
        CancellationToken::new(),
        http::Config {
            core_id: "fixture".into(),
            now: std::time::SystemTime::now,
        },
        db.store().await,
        Arc::new(Expected(db.wid)),
    )
}

#[tokio::test]
async fn action_names_are_ids_only_for_the_parameter_method() {
    isolated(|db| async move {
        // This fixture tests template selection before a domain is called.
        // A live D22 installation uses an authenticated external principal.
        let mut absent = unavailable();
        for route in domains::external_bots::ROUTES {
            disable_route(&mut absent, route.path(), "D22");
        }
        let state = state(&db).await;
        // Session classification runs before the unavailable-route check.
        let owner = core_store::test_support::workspace(db.wid, 1).0;
        owner
            .claim(
                state.store().unwrap(),
                &Call {
                    deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                    cancel: Default::default(),
                },
            )
            .await
            .unwrap();
        let app = http::router(domains::REGISTRY, state.with_unavailable(absent));
        for (action, item, action_method, item_method) in [
            (
                "/api/ext/v1/cli/sessions/start",
                "/api/ext/v1/cli/sessions/{id}",
                "POST",
                "GET",
            ),
            (
                "/api/ext/v1/memory/recall",
                "/api/ext/v1/memory/{id}",
                "GET",
                "PATCH",
            ),
            (
                "/api/ext/v1/secrets/request",
                "/api/ext/v1/secrets/{id}",
                "POST",
                "PATCH",
            ),
            (
                "/api/ext/v1/secrets/request",
                "/api/ext/v1/secrets/{id}",
                "POST",
                "DELETE",
            ),
            (
                "/api/attachments/archive",
                "/api/attachments/{id}",
                "POST",
                "GET",
            ),
        ] {
            for (method, expected, wrong) in
                [(action_method, action, item), (item_method, item, action)]
            {
                for template in [None, Some(wrong), Some(expected)] {
                    let mut req = Request::builder().method(method).uri(action);
                    if let Some(t) = template {
                        req = req.header("fixture-template", t);
                    }
                    let response = app
                        .clone()
                        .oneshot(req.body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    let status = response.status();
                    let body = to_bytes(response.into_body(), 8192).await.unwrap();
                    if template != Some(expected) {
                        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {action}");
                        assert!(!body.windows(3).any(|s| s == b"D22" || s == b"D14"));
                    } else if expected == "/api/attachments/archive" {
                        // D14 now rejects the empty upload in the JSON extractor.
                        assert_eq!(status, StatusCode::BAD_REQUEST);
                        assert!(!String::from_utf8_lossy(&body).contains("domain_unavailable"));
                    } else if expected == "/api/attachments/{id}" {
                        // The download handler runs. The synthetic context has
                        // no Files port, unlike a real composition.
                        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                        assert!(!String::from_utf8_lossy(&body).contains("domain_unavailable"));
                    } else {
                        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {action}");
                        assert!(String::from_utf8_lossy(&body).contains("D22"));
                    }
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn fallback_preserves_params_template_and_body_and_never_retries_handler_errors() {
    const ROUTES: &[Route] = &[
        Route::new("/items/archive", Timeout::Normal, || {
            get(|| async { StatusCode::NOT_FOUND }).post(|| async { StatusCode::CREATED })
        })
        .public(),
        Route::new("/items/{id}", Timeout::Normal, || {
            get(|| async { "wrong" }).patch(
                |path: MatchedPath, LegacyPath(id): LegacyPath<String>, body: String| async move {
                    format!("{} {id} {body}", path.as_str())
                },
            )
        })
        .public(),
    ];
    let state =
        http::AppState::locked(CancellationToken::new()).with_unavailable(HashMap::from([(
            (Method::POST, "/items/archive"),
            "fixture",
        )]));
    let app = http::router(&[ROUTES], state);
    for (method, status) in [("GET", 404), ("POST", 503), ("PATCH", 200)] {
        let req = Request::builder()
            .method(method)
            .uri("/items/archive?x=1")
            .body(Body::from("payload"))
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body.as_ref(), b"/items/{id} archive payload");
        }
    }
}

fn delegated_request(method: &str, path: &str, bot: &str) -> Request<Body> {
    let sample = path
        .split('/')
        .map(|s| if s.starts_with('{') { "example" } else { s })
        .collect::<Vec<_>>()
        .join("/");
    let body = serde_json::json!({"botId":bot, "id":bot});
    Request::builder()
        .method(method)
        .uri(format!("{sample}?bot={bot}"))
        .header("fixture-template", path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn finance_session_defaults_closed_across_workspace_registry() {
    isolated(finance_admission_scenario).await
}

async fn finance_admission_scenario(db: Database) {
    use core_domain::domains::finance::allowed;
    use serde_json::json;
    let state = state(&db).await;
    let ctx = core_store::test_support::workspace(db.wid, 1).0;
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: Default::default(),
    };
    let store = state.store().unwrap();
    let fence = ctx.claim(store, &call).await.unwrap();
    db.seed(store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');").await;
    let pending: Vec<_> = legacy::missing_routes()
        .into_iter()
        .map(|(route, _)| route)
        .collect();
    let mut cases = Vec::new();
    for route in domains::REGISTRY
        .iter()
        .flat_map(|routes| routes.iter())
        .chain(&pending)
    {
        let path = route.path();
        // The public Feishu scan and its signed internal receiver accept no workspace login.
        if matches!(
            path,
            "/feishu/s/{token}"
                | core_wire::domains::shared_feishu::RECEIVE
                | core_wire::domains::shared_feishu::CHANNEL_READY
        ) {
            continue;
        }
        let mut blocked = HashMap::new();
        disable_route(&mut blocked, path, "test-after-admission");
        let one = http::router(
            &[std::slice::from_ref(route)],
            state.clone().with_unavailable(blocked),
        );
        for method in [
            "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
        ] {
            let r = one
                .clone()
                .oneshot(delegated_request(method, path, "b"))
                .await
                .unwrap();
            if r.status() == 404 || r.status() == 405 {
                continue;
            }
            assert_eq!(r.status(), 503, "ordinary login rejected {method} {path}");
            if method != "HEAD" {
                let body = to_bytes(r.into_body(), 8192).await.unwrap();
                assert!(
                    String::from_utf8_lossy(&body).contains("test-after-admission"),
                    "{method} {path}"
                );
            }
            cases.push((method, path, one.clone()));
        }
    }
    assert!(cases.len() > 100);
    db.seed(store,&ctx,&fence,"INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
            VALUES(app.current_wid(),'fixture','local','fixture','g','fixture',4102444800000,'local');
            INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
            VALUES(app.current_wid(),'fixture','fixture','g','fixture')").await;
    let (_, path, app) = cases
        .iter()
        .find(|(m, p, _)| *m == "GET" && *p == "/api/agents/skills")
        .unwrap();
    let response = app
        .clone()
        .oneshot(delegated_request("GET", path, "b"))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(
        String::from_utf8_lossy(&to_bytes(response.into_body(), 8192).await.unwrap())
            .contains("此账号尚未连接金融助手")
    );
    db.seed(store,&ctx,&fence,"INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','b')").await;
    let mut passed = 0;
    for (method, path, app) in &cases {
        for bot in ["b", "wrong"] {
            let permitted = allowed(
                method,
                path,
                &format!("bot={bot}"),
                &json!({"botId":bot,"id":bot}),
                "b",
            )
            .is_ok();
            let r = app
                .clone()
                .oneshot(delegated_request(method, path, bot))
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                if permitted { 503 } else { 403 },
                "{method} {path} bot={bot}"
            );
            if permitted && bot == "b" {
                passed += 1;
            }
        }
    }
    eprintln!(
        "Finance guard {} method/path pairs, {} allowed",
        cases.len(),
        passed
    );
    assert!(passed > 0);
    for path in [
        "/api/state",
        "/api/cli-agents/stream",
        "/api/dictation/stream",
        "/api/attachments/{id}",
        "/dcp/v1/connect",
    ] {
        assert!(
            cases.iter().any(|(m, p, _)| *p == path && *m == "GET"),
            "{path}"
        );
    }
    // Verify that the admitted handler sees the original bytes, not a
    // re-serialized subset of the fields inspected during authorization.
    let echo = Route::new("/api/agents/input", Timeout::Normal, || {
        axum::routing::post(|body: String| async move { body })
    })
    .authenticate_only();
    let app = http::router(&[&[echo]], state);
    let raw = r#"{ "botId": "b", "extra":123 }"#;
    let mut req = delegated_request("POST", echo.path(), "b");
    *req.body_mut() = Body::from(raw);
    let r = app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        to_bytes(r.into_body(), 8192).await.unwrap().as_ref(),
        raw.as_bytes()
    );
    let mut mismatch = delegated_request("POST", echo.path(), "b");
    *mismatch.body_mut() = Body::from(r#"{"botId":"other"}"#);
    let r = app.oneshot(mismatch).await.unwrap();
    assert_eq!(r.status(), 403);
    let message = to_bytes(r.into_body(), 8192).await.unwrap();
    assert!(String::from_utf8_lossy(&message).contains("此委托只可访问本人的金融助手"));
}

#[tokio::test]
async fn an_inactive_store_cannot_be_treated_as_an_ordinary_login() {
    isolated(|db| async move {
        // No active writer lease, so control.check_read cannot classify the session.
        let path = "/api/unregistered-fixture";
        let route = Route::new(path, Timeout::Normal, || {
            get(|| async { "handler reached" })
        });
        let app = http::router(&[&[route]], state(&db).await);
        let response = app
            .oneshot(delegated_request("GET", path, "b"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    })
    .await
}

#[test]
fn cli_queue_is_registered_once_and_live_posts_have_no_placeholder() {
    for registry in [JOBS, APPLE_JOBS, FINANCE_JOBS, BOTH_JOBS] {
        for name in [
            "memory.health",
            "cli.translation",
            "cli.supervision",
            "cli.fork",
            "cli.queue",
            "cli.attention",
            "cli.requests",
            "cli.image_sweep",
            "queue.prune",
        ] {
            assert_eq!(
                registry
                    .iter()
                    .flat_map(|jobs| jobs.iter())
                    .filter(|job| job.name == name)
                    .count(),
                1,
                "{name}"
            );
        }
        for unscheduled in ["cli.summary", "cli.next_step"] {
            assert_eq!(
                registry
                    .iter()
                    .flat_map(|jobs| jobs.iter())
                    .filter(|job| job.name == unscheduled)
                    .count(),
                0,
                "{unscheduled}"
            );
        }
    }
    let absent = unavailable();
    for path in [
        "/api/cli-agents/translation-settings",
        "/api/cli-agents/translate",
        "/api/cli-agents/fork",
        "/api/cli-agents/fork-message",
        "/api/cli-agents/start",
        "/api/cli-agents/send",
        "/api/cli-agents/interrupt",
        "/api/cli-agents/answer",
        "/api/cli-agents/continue",
        "/api/cli-agents/queue/steer",
        "/api/cli-agents/queue/resume",
        "/api/cli-agents/sessions/archive",
        "/api/cli-agents/sessions/restore",
        "/api/cli-agents/sessions/worker-history",
        "/api/cli-agents/sessions/delete",
        "/api/cli-agents/attach",
        "/api/cli-agents/images",
        "/api/cli-agents/file/site",
    ] {
        assert!(
            domains::cli_sessions::ROUTES
                .iter()
                .any(|r| r.path() == path),
            "{path}"
        );
        assert!(!absent.contains_key(&(Method::POST, path)), "{path}");
    }
    for path in [
        "/api/cli-agents/translation-settings",
        "/api/cli-agents/next-step/settings",
        "/api/cli-agents/summary-settings",
        "/api/cli-agents/session-summary",
        "/api/cli-agents/items",
        "/api/cli-agents/search",
        "/api/cli-agents/file/raw",
        "/api/cli-agents/site/{*path}",
        "/api/cli-agents/images/{id}",
    ] {
        assert!(
            domains::cli_sessions::ROUTES
                .iter()
                .any(|r| r.path() == path)
        );
        assert!(!absent.contains_key(&(Method::GET, path)), "{path}");
    }
    assert!(!absent.contains_key(&(Method::PUT, "/api/cli-agents/next-step/settings")));
    for path in [
        "/api/wecom/save",
        "/api/wecom/bind/start",
        "/api/wecom/toggle",
        "/api/wecom/delete",
    ] {
        assert!(domains::wecom::ROUTES.iter().any(|r| r.path() == path));
        assert!(!absent.contains_key(&(Method::POST, path)), "{path}");
    }
    assert!(!absent.contains_key(&(Method::GET, "/api/wecom")));
    assert!(absent.contains_key(&(Method::PUT, "/api/cli-agents/summary-settings")));
}

#[test]
fn unavailable_d25_audit_only_disables_retired_summary_settings_put_with_precise_label() {
    let absent = unavailable();
    let cli_paths: std::collections::HashSet<&'static str> = domains::cli_sessions::ROUTES
        .iter()
        .map(Route::path)
        .collect();
    let disabled_cli: Vec<(Method, &'static str, &'static str)> = absent
        .iter()
        .filter(|((_, path), _)| cli_paths.contains(path))
        .map(|((method, path), label)| (method.clone(), *path, *label))
        .collect();
    assert_eq!(
        disabled_cli,
        vec![(
            Method::PUT,
            "/api/cli-agents/summary-settings",
            "D25 retired: PUT /api/cli-agents/summary-settings",
        )],
        "every active D25 route must be enabled; only retired PUT /summary-settings may stay disabled"
    );
    let labels: std::collections::BTreeSet<&'static str> = absent.values().copied().collect();
    assert!(
        !labels.contains("D25 CLI assistance"),
        "startup unavailable label must not misleadingly claim D25 CLI assistance is unavailable"
    );
    assert!(labels.contains("D21 finance / Stock"));
    assert!(labels.contains("D25 retired: PUT /api/cli-agents/summary-settings"));
}
