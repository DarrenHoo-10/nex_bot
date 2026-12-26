use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::post,
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{
        groups::{DRAIN, Reader, Runtime},
        vault::VaultKey,
    },
};
use core_store::{
    Store, WriteTx,
    domains::groups::Services,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::Value;
use std::time::Duration;

pub struct Groups(pub Box<dyn Runtime<PgWrite>>, pub Box<dyn Reader<PgRead>>);
pub const ROUTES: &[Route] = &[
    Route::new("/api/groups/create", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/defaults", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/delete", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/dispatch-consent", Timeout::Normal, || {
        post(handle)
    }),
    Route::new("/api/groups/file", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/get", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/history", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/list", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/mention", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/read", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/resume", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/retry", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/search", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/send", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/stop", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/summarize", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/update", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/update-defaults", Timeout::Normal, || {
        post(handle)
    }),
    Route::new("/api/groups/upload", Timeout::Upload, || post(handle)).body_limit(36_000_000),
];

async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let groups = state.service::<Groups>()?;
    let key = state.service::<VaultKey>()?;
    let svc = Services {
        port: &*groups.0,
        key: &key,
    };
    let op = path
        .as_str()
        .strip_prefix("/api/groups/")
        .ok_or(core_domain::CoreError::NotFound)?;
    if op == "file" {
        let file = state
            .store()?
            .read(&ctx)
            .await?
            .group_file_snapshot(
                &*groups.1,
                core_domain::domains::todos::text(&input.value["groupId"], 100)?,
                core_domain::domains::todos::text(&input.value["attachmentId"], 100)?,
            )
            .await?;
        let body = tokio::task::spawn_blocking(move || file.open(&key))
            .await
            .map_err(|_| core_domain::CoreError::Internal)??;
        return Ok(legacy(LegacyResponse { status: 200, body }));
    }
    let body = state
        .store()?
        .read(&ctx)
        .await?
        .read_group(&*groups.1, &svc, op, &input.value)
        .await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

async fn handle(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let groups = state.service::<Groups>()?;
    let key = state.service::<VaultKey>()?;
    let svc = Services {
        port: &*groups.0,
        key: &key,
    };
    let op = path
        .as_str()
        .strip_prefix("/api/groups/")
        .ok_or(core_domain::CoreError::NotFound)?;
    if op == "upload" {
        let groups = groups.clone();
        let key = key.clone();
        let group = core_domain::domains::todos::text(&input.value["groupId"], 100)?.to_owned();
        let value = input.value;
        let file = tokio::task::spawn_blocking(move || {
            core_store::domains::groups::PreparedUpload::prepare(
                &Services {
                    port: &*groups.0,
                    key: &key,
                },
                &value,
            )
        })
        .await
        .map_err(|_| core_domain::CoreError::Internal)??;
        let mut tx = state.store()?.write(&ctx, &fence).await?;
        let body = tx.store_group_upload(&svc, &group, file).await?;
        tx.commit().await?;
        return Ok(legacy(LegacyResponse { status: 200, body }));
    };
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let body = tx.group_command(&svc, op, &input.value).await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: DRAIN,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let groups = run.state.service::<Groups>()?;
            let key = run.state.service::<VaultKey>()?;
            let svc = Services {
                port: &*groups.0,
                key: &key,
            };
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            let more = tx
                .drain_groups(&svc, matches!(run.phase, jobs::Phase::Recover))
                .await?;
            tx.commit_workflow_batch(&run.stop).await?;
            Ok(Some(
                tokio::time::Instant::now()
                    + if more {
                        Duration::from_millis(1)
                    } else {
                        Duration::from_secs(60)
                    },
            ))
        })
    },
}];
