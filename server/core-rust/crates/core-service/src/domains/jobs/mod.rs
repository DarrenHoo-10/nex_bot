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
        approvals::owner,
        jobs::{RECOVER, Reader, Runtime},
        todos::text,
        vault::VaultKey,
    },
};
use core_store::{
    Store, WriteTx,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::time::Duration;
pub struct JobViews(pub Box<dyn Reader<PgRead>>);
pub struct Services {
    pub runtime: Box<dyn Runtime<PgWrite>>,
    pub reader: Box<dyn Reader<PgRead>>,
}
fn writes() -> MethodRouter<AppState> {
    post(change).put(change).patch(change).delete(change)
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/jobs/history", Timeout::Normal, || get(read)),
    Route::new("/api/jobs/detail", Timeout::Normal, || get(read)),
    Route::new("/api/jobs/visual", Timeout::Normal, || get(read)),
    Route::new("/api/jobs/archive", Timeout::Normal, writes),
    Route::new("/api/jobs/restore", Timeout::Normal, writes),
    Route::new("/api/jobs/input", Timeout::Normal, writes),
    Route::new("/api/jobs/keep", Timeout::Normal, writes),
    Route::new("/api/jobs/split/stop", Timeout::Normal, writes),
    Route::new("/api/jobs/stop", Timeout::Normal, writes),
];
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    path: MatchedPath,
    LegacyQuery(query): LegacyQuery<Value>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let full;
    let views;
    let reader = if let Some(svc) = state.optional_service::<Services>() {
        full = svc;
        &*full.reader
    } else {
        views = state.service::<JobViews>()?;
        &*views.0
    };
    let mut tx = state.store()?.read(&ctx).await?;
    let body = match path.as_str() {
        "/api/jobs/history" => {
            tx.job_page(
                reader,
                text(&query["botId"], 100)?,
                &json!({"scope":"history","offset":query["offset"],"limit":query["limit"]}),
                None,
            )
            .await?
        }
        "/api/jobs/detail" => tx.job_detail(reader, text(&query["id"], 100)?).await?,
        _ => tx.job_visual(reader, text(&query["id"], 100)?).await?,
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
    let session = owner(&ctx)?;
    let svc = state.service::<Services>()?;
    let port = &*svc.runtime;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let data = &input.value;
    let mut status = 200;
    let body = match path.as_str() {
        "/api/jobs/archive" | "/api/jobs/restore" => {
            tx.change_archive(
                port,
                if path.as_str().ends_with("archive") {
                    "archive"
                } else {
                    "restore"
                },
                data,
                "manual",
                None,
            )
            .await?
        }
        "/api/jobs/input" => {
            status = 202;
            tx.job_input(port, data, "direct", Some(session), false)
                .await?
        }
        "/api/jobs/keep" => {
            let kept = tx.keep_job(port, data, None).await?;
            json!({"id":kept["botId"],"name":kept["name"]})
        }
        "/api/jobs/split/stop" => tx.stop_split(port, text(&data["splitId"], 100)?).await?,
        _ => tx.stop_job(port, data, "用户停止了后台任务").await?,
    };
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status, body }))
}
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: RECOVER,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &[RECOVER],
        run: |run| {
            Box::pin(async move {
                let svc = run.state.service::<Services>()?;
                let key = run.state.service::<VaultKey>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx.recover_jobs(&*svc.runtime, &key).await?;
                let batch = tx.commit_workflow_batch(RECOVER).await?;
                let delay = Duration::from_millis(if more { 1 } else { 60000 });
                Ok(crate::domains::routines::next_batch(batch, delay).await)
            })
        },
    },
    jobs::Job {
        name: "jobs.archive",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["jobs.archive"],
        run: |run| {
            Box::pin(async move {
                let svc = run.state.service::<Services>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx.sweep_jobs(&*svc.runtime).await?;
                let batch = tx.commit_workflow_batch("jobs.archive").await?;
                let delay = Duration::from_millis(if more { 1 } else { 3600000 });
                Ok(crate::domains::routines::next_batch(batch, delay).await)
            })
        },
    },
];
