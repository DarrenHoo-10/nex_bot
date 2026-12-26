//! D10 · GET /api/todos, also the reference protected read route.
use crate::http::Required;
use crate::{
    WorkspaceState,
    http::{ApiError, Route, Timeout, legacy},
};
use axum::{extract::State, response::Response, routing::get};
use core_domain::access::WorkspaceContext;
use core_store::Store;
use core_wire::public::LegacyResponse;

pub const ROUTES: &[Route] = &[Route::new("/api/todos", Timeout::Normal, || get(list))];

async fn list(
    State(state): State<WorkspaceState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    let owner = core_domain::domains::todos::owner(&ctx)?;
    let today = core_domain::domains::todos::today((state.config()?.now)())?;
    let mut tx = state.store()?.read(&ctx).await?;
    let items = tx.list_todos(owner, &today).await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"items":items}),
    }))
}

#[cfg(test)]
mod tests;
