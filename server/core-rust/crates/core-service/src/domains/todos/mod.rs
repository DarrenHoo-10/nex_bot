//! D10 · Owner todo panel and daily preference.
pub mod nex;
use crate::http::{LegacyJson, Required};
use axum::{extract::MatchedPath, routing::post};
use core_domain::{
    access::WriteFence,
    domains::todos::{self, Hooks},
};
use core_store::{WriteTx, postgres::PgWrite};
use serde_json::Value;

pub struct Services(pub Box<dyn Hooks<PgWrite>>);
use crate::{
    WorkspaceState,
    http::{ApiError, Route, Timeout, legacy},
};
use axum::{extract::State, response::Response, routing::get};
use core_domain::access::WorkspaceContext;
use core_store::Store;
use core_wire::public::LegacyResponse;

pub const ROUTES: &[Route] = &[
    Route::new("/api/todos", Timeout::Normal, || get(list)),
    Route::new("/api/todos/save", Timeout::Normal, || {
        post(mutate).put(mutate).patch(mutate).delete(mutate)
    }),
    Route::new("/api/todos/action", Timeout::Normal, || {
        post(mutate).put(mutate).patch(mutate).delete(mutate)
    }),
    Route::new("/api/todos/daily-panel", Timeout::Normal, || post(mutate)),
];
async fn mutate(
    State(state): State<WorkspaceState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    todos::owner(&ctx)?;
    let date = todos::today((state.config()?.now)())?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let body = match path.as_str() {
        "/api/todos/daily-panel" => tx.daily_panel(&input.value["action"], &date).await?,
        "/api/todos/save" => {
            tx.save_todo(&*state.service::<Services>()?.0, &input.value, &date)
                .await?
        }
        _ => {
            tx.act_todo(&*state.service::<Services>()?.0, &input.value, &date)
                .await?
        }
    };
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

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
pub(crate) mod tests;
