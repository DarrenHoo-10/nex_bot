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
        let app = http::router(domains::REGISTRY, state(&db).await.with_unavailable(absent));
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
