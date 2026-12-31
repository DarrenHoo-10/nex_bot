use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, legacy};
use axum::{extract::State, response::Response, routing::post};
use core_domain::{
    CoreError,
    access::{WorkspaceContext, WriteFence},
};
use core_store::{Store, WriteTx};
use core_wire::{domains::sync_push::Binding, public::LegacyResponse};

pub const ROUTES: &[Route] = &[];
pub(crate) const BIND: &str = "/internal/push/bind";
pub(crate) const CHECK: &str = "/internal/push/check";
pub const INTERNAL_ROUTES: &[Route] = &[
    Route::new(BIND, Timeout::Normal, || post(binding)),
    Route::new(CHECK, Timeout::Normal, || post(check)).authenticate_only(),
];
async fn binding(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Binding>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &input)?;
    let b = input.value;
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
    authorize(&ctx, &input)?;
    let current = state
        .store()?
        .read(&ctx)
        .await?
        .current_push_binding(&input.value)
        .await?;
    answer(current)
}
fn authorize(ctx: &WorkspaceContext, input: &LegacyJson<Binding>) -> Result<(), ApiError> {
    super::identity::check_service_body(ctx, &input.raw)?;
    let b = &input.value;
    // D02 derives this capability from the signed sending workspace, never the body.
    if super::identity::service_target(ctx, "push")? != b.target
        || !ctx.capabilities().contains(&format!("push:{}", b.target))
    {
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
