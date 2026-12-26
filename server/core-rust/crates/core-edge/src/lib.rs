pub mod domains;
// G and W share only the HTTP boundary, never the other process's registry.
#[path = "../../../http/mod.rs"]
pub mod http;

pub use http::AppState as EdgeState;
pub const OWNER: http::jobs::Owner = http::jobs::Owner::Edge;

pub fn router(state: EdgeState) -> axum::Router {
    http::router(domains::REGISTRY, state)
}
