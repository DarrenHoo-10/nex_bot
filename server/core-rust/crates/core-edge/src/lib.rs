#[cfg(feature = "site")]
pub mod compose;
pub mod composition;
pub mod domains;
#[path = "../../../http/mod.rs"]
pub mod http;
#[cfg(any(unix, test))]
pub mod probes;

use axum::{Router, extract::Request, response::Response, routing::any};
use core_domain::{CoreError, ports::Call};
use core_wire::public::RouteId;
pub use http::AppState as EdgeState;
use http::Route;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};
pub const OWNER: http::jobs::Owner = http::jobs::Owner::Edge;

/// Applied to every public route, including errors, proxies and static assets.
pub type PublicSecurity = fn(Router, &EdgeState) -> Router;

pub fn router(state: EdgeState) -> Router {
    if let Some(g) = state.optional_service::<std::sync::Arc<domains::identity::Gateway>>()
        && g.is_unified()
    {
        return domains::identity::unified::router(g.as_ref().clone(), state);
    }
    public_routes(
        &state,
        domains::REGISTRY,
        domains::identity::PROXY_ROUTES,
        domains::public_assets::STATIC_ROUTES,
        domains::identity::PUBLIC_SECURITY,
    )
}

pub fn internal_router(state: EdgeState) -> Router {
    http::router(domains::INTERNAL_REGISTRY, state)
}

fn public_routes(
    state: &EdgeState,
    local: &[&[Route]],
    proxy: &[Route],
    assets: &[Route],
    security: Option<PublicSecurity>,
) -> Router {
    // Separate matchers let an asset wildcard coexist with proxy templates.
    // Neither a rejection nor a backend 404 may fall through to another owner.
    let assets = http::routes(&[assets], state)
        .method_not_allowed_fallback(http::missing)
        .fallback(http::missing);
    // Both a method miss and a path miss must enter the same credential
    // check. A wildcard alone does not match either API root.
    let auth = state.clone();
    let missing = move |request: Request| public_missing(auth.clone(), request);
    let mut fallback = Router::new();
    for path in ["/api", "/api/", "/api/{*path}"] {
        fallback = fallback.route(path, any(missing.clone()));
    }
    let proxy = http::routes(&[proxy], state)
        .method_not_allowed_fallback(missing.clone())
        .fallback_service(fallback.fallback_service(assets));
    let app = http::routes(local, state)
        .method_not_allowed_fallback(missing)
        .fallback_service(proxy);
    let app = match security {
        Some(layer) => layer(app, state),
        None => app,
    };
    http::with_request_ids(app)
}

async fn public_missing(state: EdgeState, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let path = parts.uri.path();
    if path != "/api" && !path.starts_with("/api/") {
        return http::missing(parts.uri).await;
    }
    let call = Call {
        cancel: state.shutdown.child_token(),
        deadline: Instant::now() + Duration::from_secs(90),
    };
    let _guard = call.cancel.clone().drop_guard();
    let auth = state.authorize(RouteId("/api/{*path}"), &parts, &call);
    let failure = match timeout_at(call.deadline, auth).await {
        Ok(Ok(_)) => CoreError::NotFound,
        Ok(Err(error)) => error,
        Err(_) => CoreError::Timeout,
    };
    http::errors::api(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
        routing::get,
    };
    use http::Timeout;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    #[tokio::test]
    async fn edge_prioritizes_local_then_proxy_then_static_and_isolates_internal() {
        let state = EdgeState::locked(CancellationToken::new());
        let public = public_routes(
            &state,
            &[
                &[
                    Route::new("/api/local", Timeout::Normal, || get(|| async { "local" }))
                        .public(),
                ],
            ],
            &[Route::new("/api/{target}", Timeout::Long, || get(|| async { "proxy" })).public()],
            &[Route::new("/{*file}", Timeout::Normal, || get(|| async { "asset" })).public()],
            None,
        );
        let private =
            http::router(
                &[&[
                    Route::new("/control", Timeout::Normal, || get(|| async { "private" }))
                        .public(),
                ]],
                state,
            );
        for (app, path, status, expected) in [
            (&public, "/api/local", 200, "local"),
            (&public, "/api/other", 200, "proxy"),
            (&public, "/index.html", 200, "asset"),
            (&public, "/control", 200, "asset"),
            (&private, "/control", 200, "private"),
            (&private, "/index.html", 404, ""),
        ] {
            let response = app
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).expect("fixture"))
                .await
                .expect("response");
            assert_eq!(response.status(), status);
            assert_eq!(
                to_bytes(response.into_body(), 100).await.expect("bytes"),
                expected
            );
        }
        let response = public
            .oneshot(
                Request::get("/api/never/registered")
                    .body(Body::empty())
                    .expect("fixture"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), 401);
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header, request::Parts},
        middleware::{self, Next},
        routing::{get, post},
    };
    use core_domain::access::WorkspaceContext;
    use core_store::postgres::fixture::isolated;
    use futures_util::future::BoxFuture;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    struct Auth(&'static str, WorkspaceContext);
    impl http::RequestAuth for Auth {
        fn authorize<'a>(
            &'a self,
            _: RouteId,
            parts: &'a Parts,
            _: &'a Call,
        ) -> BoxFuture<'a, core_domain::Result<WorkspaceContext>> {
            Box::pin(async move {
                if parts.headers.contains_key(self.0) {
                    Ok(self.1.clone())
                } else {
                    Err(CoreError::Unauthorized)
                }
            })
        }
    }

    fn security(app: Router, _: &EdgeState) -> Router {
        app.layer(middleware::from_fn(|req: Request, next: Next| async move {
            let mut response = next.run(req).await;
            response.headers_mut().insert(
                header::REFERRER_POLICY,
                axum::http::HeaderValue::from_static("no-referrer"),
            );
            response
        }))
    }

    #[tokio::test]
    async fn wrong_methods_and_api_roots_never_reach_assets_or_bypass_public_auth() {
        isolated(|db| async move {
            let ctx = core_store::test_support::workspace(db.wid, 1).0;
            let store = db.edge_store().await;
            let make = |header| {
                EdgeState::new(
                    CancellationToken::new(),
                    http::Config {
                        core_id: "fixture".into(),
                        now: std::time::SystemTime::now,
                    },
                    store.clone(),
                    Arc::new(Auth(header, ctx.clone())),
                )
            };
            let local = &[Route::new("/api/local", http::Timeout::Normal, || {
                post(|| async {})
            })];
            let public = public_routes(
                &make("cookie"),
                &[local],
                &[Route::new("/api/proxy", http::Timeout::Normal, || {
                    get(|| async {})
                })],
                &[Route::new("/{*file}", http::Timeout::Normal, || {
                    get(|| async { "asset" })
                })
                .public()],
                Some(security),
            );
            let private = http::router(&[local], make("x-internal"));
            for (method, path) in [
                ("GET", "/api"),
                ("POST", "/api/"),
                ("GET", "/api/missing"),
                ("GET", "/api/local"),
                ("PUT", "/api/proxy"),
            ] {
                for (credential, status) in [("x-internal", 401), ("cookie", 404)] {
                    let request = Request::builder()
                        .uri(path)
                        .method(method)
                        .header(credential, "fixture")
                        .body(Body::empty())
                        .expect("request");
                    let response = public.clone().oneshot(request).await.expect("response");
                    assert_eq!(response.status(), status, "{method} {path}");
                    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
                }
            }
            for (app, path, method, header, status, secured) in [
                (&public, "/asset", "GET", "cookie", 200, true),
                (&public, "/api/proxy", "GET", "cookie", 200, true),
                (&public, "/api/local", "POST", "x-internal", 401, true),
                (&private, "/api/local", "POST", "cookie", 401, false),
                (&private, "/api/local", "GET", "cookie", 404, false),
                (&private, "/api/unknown", "GET", "cookie", 404, false),
            ] {
                let request = Request::builder()
                    .uri(path)
                    .method(method)
                    .header(header, "fixture")
                    .body(Body::empty())
                    .expect("request");
                let response = app
                    .clone()
                    .oneshot(request)
                    .await
                    .expect("private response");
                assert_eq!(response.status(), status);
                assert_eq!(
                    response.headers().contains_key(header::REFERRER_POLICY),
                    secured
                );
            }
        })
        .await;
    }
}
