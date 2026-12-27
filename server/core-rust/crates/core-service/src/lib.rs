#[cfg(feature = "local-compose")]
pub mod compose;
pub mod composition;
pub mod domains;
// G and W share only the HTTP boundary, never the other process's registry.
#[path = "../../../http/mod.rs"]
pub mod http;

pub use http::AppState as WorkspaceState;
pub const OWNER: http::jobs::Owner = http::jobs::Owner::Workspace;

pub fn router(state: WorkspaceState) -> axum::Router {
    http::router(domains::REGISTRY, state)
}

#[cfg(test)]
mod registration_example;
