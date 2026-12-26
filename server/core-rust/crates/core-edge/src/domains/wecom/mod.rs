//! Internal only. The verified service principal names the target workspace.
use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{extract::State, response::Response, routing::post};
use core_domain::{
    CoreError,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::wecom::text,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
pub const ROUTES: &[Route] = &[];
pub const INTERNAL_ROUTES: &[Route] = &[Route::new(
    "/internal/wecom/registry",
    Timeout::Normal,
    || post(registry),
)];
async fn registry(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let Principal::Callback(peer) = ctx.principal() else {
        return Err(CoreError::Forbidden.into());
    };
    let target = peer
        .strip_prefix("wecom:")
        .and_then(|v| uuid::Uuid::parse_str(v).ok())
        .ok_or(CoreError::Forbidden)?;
    let v = &input.value;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    tx.wecom_registry(
        target,
        text(&v["action"], 12)?,
        text(&v["botId"], 128)?,
        text(&v["connectorId"], 100)?,
    )
    .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "wecom.registry",
    owner: jobs::Owner::Edge,
    schedule: jobs::Schedule::Every(std::time::Duration::from_secs(15)),
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            loop {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx.wecom_expire().await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            Ok(None)
        })
    },
}];
