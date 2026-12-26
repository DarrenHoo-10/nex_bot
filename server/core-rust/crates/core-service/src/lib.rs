pub mod domains;
// G and W share only the HTTP boundary, never the other process's registry.
#[path = "../../../http/mod.rs"]
pub mod http;

pub fn router(shutdown: tokio_util::sync::CancellationToken) -> axum::Router {
    http::router(domains::REGISTRY, shutdown)
}
