pub mod domains;
#[path = "../../../http/mod.rs"]
pub mod http;

use axum::{Router, routing::any};
pub use http::AppState as EdgeState;
use http::{Route, Timeout};
pub const OWNER: http::jobs::Owner = http::jobs::Owner::Edge;

pub fn router(state: EdgeState) -> Router {
    public_routes(
        &state,
        domains::REGISTRY,
        domains::identity::PROXY_ROUTES,
        domains::public_assets::STATIC_ROUTES,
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
) -> Router {
    // Separate matchers let an asset wildcard coexist with proxy templates.
    // Neither a rejection nor a backend 404 may fall through to another owner.
    let assets = http::routes(&[assets], state).fallback(http::missing);
    let unknown =
        Route::new("/api/{*path}", Timeout::Normal, || any(http::missing)).authenticate_only();
    let fallback = http::routes(&[&[unknown]], state).fallback_service(assets);
    let proxy = http::routes(&[proxy], state).fallback_service(fallback);
    http::with_request_ids(http::routes(local, state).fallback_service(proxy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
        routing::get,
    };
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
