use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::post,
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{
        groups::{
            DRAIN, Reader, Runtime,
            work::{WorkDecision, WorkInput},
        },
        vault::VaultKey,
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::groups::{SealedFile, Services},
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::time::Duration;

pub(crate) trait WorkJudge: Send + Sync {
    fn available(&self) -> bool;
    fn decide<'a>(
        &'a self,
        input: &'a WorkInput,
        call: &'a Call,
    ) -> BoxFuture<'a, Option<WorkDecision>>;
}
pub(crate) struct WorkRouting(pub Box<dyn WorkJudge>);

/// Readers can retain a per-request directory, never shared between workspaces.
pub struct Directory(pub fn() -> Box<dyn Reader<PgRead>>);
pub struct Groups(pub Box<dyn Runtime<PgWrite>>, pub Box<dyn Reader<PgRead>>);
pub const ROUTES: &[Route] = &[
    Route::new("/api/groups/board/list", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/board/write", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/create", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/defaults", Timeout::Normal, || post(read)).authenticate_only(),
    Route::new("/api/groups/delete", Timeout::Normal, || post(handle)),
    Route::new("/api/groups/dispatch-consent", Timeout::Normal, || {
        post(handle)
    }),
    Route::new("/api/groups/file", Timeout::Long, || post(read)).authenticate_only(),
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
    Route::new("/api/groups/work", Timeout::Normal, || post(handle)),
];

pub(crate) async fn download_object(
    files: &crate::domains::attachments::Files,
    file: &SealedFile,
) -> core_domain::Result<String> {
    let (id, key, digest, size) = file.remote()?.ok_or(core_domain::CoreError::Conflict)?;
    files
        .read_object_limited(
            &id,
            key,
            digest,
            crate::domains::attachments::ciphertext_bound(size),
        )
        .await
}

async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<core_domain::ports::Call>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let groups = state.optional_service::<Groups>();
    let local;
    let reader = if let Some(full) = &groups {
        &*full.1
    } else {
        local = (state.service::<Directory>()?.0)();
        &*local
    };
    let key = state.service::<VaultKey>()?;
    let op = path
        .as_str()
        .strip_prefix("/api/groups/")
        .ok_or(core_domain::CoreError::NotFound)?;
    if op == "file" {
        let group = core_domain::domains::todos::text(&input.value["groupId"], 100)?;
        let id = core_domain::domains::todos::text(&input.value["attachmentId"], 100)?;
        let store = state.store()?;
        let file = store
            .read(&ctx)
            .await?
            .group_file_snapshot(reader, group, id)
            .await?;
        let downloaded = if file.remote()?.is_some() {
            let files = state.service::<crate::domains::attachments::Files>()?;
            let value = download_object(&files, &file).await?;
            files.auth.recheck(&ctx, &call).await?;
            if store
                .read(&ctx)
                .await?
                .group_file_snapshot(reader, group, id)
                .await?
                != file
            {
                return Err(core_domain::CoreError::Forbidden.into());
            }
            Some(value)
        } else {
            None
        };
        let body = tokio::task::spawn_blocking(move || file.open(&key, downloaded))
            .await
            .map_err(|_| core_domain::CoreError::Internal)??;
        return Ok(legacy(LegacyResponse { status: 200, body }));
    }
    let body = state
        .store()?
        .read(&ctx)
        .await?
        .group_query(reader, None, op, &input.value)
        .await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

async fn plan_work(
    state: &AppState,
    ctx: &WorkspaceContext,
    key: &VaultKey,
    input: &Value,
    call: &Call,
) -> Option<(WorkInput, WorkDecision)> {
    let routing = state.optional_service::<WorkRouting>()?;
    if !routing.0.available() || call.check().is_err() {
        return None;
    }
    // Leave time for the real send even if the optional classifier stalls.
    // Release the snapshot and its connection before any outbound request.
    if call
        .deadline
        .saturating_duration_since(tokio::time::Instant::now())
        < Duration::from_secs(2)
    {
        return None;
    }
    let prepared = tokio::time::timeout(Duration::from_millis(350), async {
        let mut tx = state.store().ok()?.read(ctx).await.ok()?;
        tx.prepare_group_work(key, input).await.ok()?
    })
    .await
    .ok()??;
    let decision = routing.0.decide(&prepared, call).await?;
    Some((prepared, decision))
}

async fn handle(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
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
    let plan = if op == "send"
        && input.value["discuss"].is_null()
        && input.value["workId"].is_null()
        && input.value["quoteId"].is_null()
        && input.value["assign"] != true
        && input.value["content"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        plan_work(&state, &ctx, &key, &input.value, &call).await
    } else {
        None
    };
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let body = tx
        .group_command_planned(
            &svc,
            op,
            &input.value,
            plan.as_ref().map(|(input, decision)| (input, decision)),
        )
        .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: DRAIN,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    wake_topics: &[DRAIN],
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
            let delay = Duration::from_millis(if more {
                1
            } else {
                tx.group_drain_delay_ms().await?
            });
            let batch = tx.commit_workflow_batch(DRAIN).await?;
            Ok(crate::domains::routines::next_batch(batch, delay).await)
        })
    },
}];
