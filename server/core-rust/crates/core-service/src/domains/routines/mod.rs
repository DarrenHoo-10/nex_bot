use crate::http::{
    ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, jobs, legacy,
};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::{MethodRouter, get, post},
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{
        routines::*,
        todos::{owner, text},
    },
};
use core_store::{
    Store, WriteTx,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::Value;
use std::time::Duration;
pub struct Occurrences(pub Box<dyn Reader<PgRead>>);
pub struct Services {
    pub runtime: Box<dyn Runtime<PgWrite>>,
    pub reader: Box<dyn Reader<PgRead>>,
    pub local_zone: String,
}
fn writes() -> MethodRouter<AppState> {
    post(change).put(change).patch(change).delete(change)
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/routines", Timeout::Normal, writes),
    Route::new("/api/routines/run", Timeout::Normal, writes),
    Route::new("/api/routines/toggle", Timeout::Normal, writes),
    Route::new("/api/routines/delete", Timeout::Normal, writes),
    Route::new("/api/routines/occurrence", Timeout::Normal, || get(detail)),
];
async fn detail(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyQuery(query): LegacyQuery<Value>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let id = text(&query["id"], 256)?;
    let mut tx = state.store()?.read(&ctx).await?;
    let body = if let Some(svc) = state.optional_service::<Services>() {
        tx.occurrence(id, &*svc.reader).await?
    } else {
        tx.occurrence(id, &*state.service::<Occurrences>()?.0)
            .await?
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
}
async fn change(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let svc = state.service::<Services>()?;
    let action = path
        .as_str()
        .strip_prefix("/api/routines/")
        .unwrap_or("save");
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let body = tx
        .change_routine(&*svc.runtime, action, &input.value, &svc.local_zone)
        .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}
/// The supervisor listens for notifications while a due job runs. Hold
/// its earliest retry outside the transaction so a burst of notifications
/// cannot bypass backoff. Cancellation drops only this wait, never a write.
pub(crate) async fn next_batch(
    batch: core_store::domains::routines::WorkflowBatch,
    normal: Duration,
) -> Option<tokio::time::Instant> {
    use core_store::domains::routines::WorkflowBatch;
    let now = tokio::time::Instant::now();
    Some(match batch {
        WorkflowBatch::Complete => now + normal,
        WorkflowBatch::Deferred(delay) => {
            tokio::time::sleep_until(now + delay.min(Duration::from_secs(2))).await;
            now + delay
        }
    })
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: DUE,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::ExactDue,
    stop: jobs::Stop::Cancel,
    wake_topics: &[DUE],
    run: |run| {
        Box::pin(async move {
            let svc = run.state.service::<Services>()?;
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            let delay = tx.tick_routines(&*svc.runtime).await?;
            let batch = tx.commit_workflow_batch(DUE).await?;
            Ok(next_batch(batch, Duration::from_millis(delay)).await)
        })
    },
}];
