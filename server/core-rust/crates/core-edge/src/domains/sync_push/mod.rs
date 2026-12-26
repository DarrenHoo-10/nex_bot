use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, legacy};
use axum::{extract::State, response::Response, routing::post};
use core_domain::{
    CoreError,
    access::{WorkspaceContext, WriteFence},
};
use core_store::{Store, WriteTx};
use core_wire::{domains::sync_push::Binding, public::LegacyResponse};

pub const ROUTES: &[Route] = &[];
pub const INTERNAL_ROUTES: &[Route] = &[
    Route::new("/internal/push/bind", Timeout::Normal, || post(binding)),
    Route::new("/internal/push/check", Timeout::Normal, || post(check)).authenticate_only(),
];
async fn check(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    input: LegacyJson<Binding>,
) -> Result<Response, ApiError> {
    let b = input.value;
    if !ctx.capabilities().contains(&format!("push:{}", b.target)) {
        return Err(CoreError::Forbidden.into());
    }
    let current = state
        .store()?
        .read(&ctx)
        .await?
        .current_push_binding(&b)
        .await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"current":current}),
    }))
}
async fn binding(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Binding>,
) -> Result<Response, ApiError> {
    let b = input.value;
    authorize(&ctx, &b)?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let current = tx.push_binding(&b, true).await?;
    tx.commit().await?;
    answer(current)
}
async fn check(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    input: LegacyJson<Binding>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &input.value)?;
    let current = state
        .store()?
        .read(&ctx)
        .await?
        .current_push_binding(&input.value)
        .await?;
    answer(current)
}
fn authorize(ctx: &WorkspaceContext, b: &Binding) -> Result<(), ApiError> {
    // D02 derives this capability from the signed sending workspace, never the body.
    if !ctx.capabilities().contains(&format!("push:{}", b.target)) {
        return Err(CoreError::Forbidden.into());
    }
    Ok(())
}
fn answer(current: bool) -> Result<Response, ApiError> {
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"current":current}),
    }))
}
