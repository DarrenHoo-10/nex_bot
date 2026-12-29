//! D06 workspace endpoints. All cross-domain mutations use the same PgWrite.
use crate::http::{
    self, ApiError, AppState, LegacyJson, LegacyPath, Required, Route, Timeout, jobs, legacy,
};
use axum::{
    extract::State,
    http::Method,
    response::{IntoResponse, Response},
    routing::{MethodFilter, get, on, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::bots::*,
    legacy_crypto::WorkspaceCipher,
};
use core_store::{
    Store, WriteTx,
    domains::bots::{Cleaners, ObjectResult, PreparedAvatar, SWEEP},
    domains::identity::protection::ProtectionLog,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub struct Bots {
    /// Share the workspace writer opened once with ProtectionLog::open_workspace.
    pub protection: ProtectionLog,
    pub cipher: Arc<WorkspaceCipher>,
    pub links: Arc<dyn Links<PgWrite>>,
    pub reads: Arc<dyn ReadLinks<PgRead>>,
    pub objects: Arc<dyn Objects>,
    pub cleaners: Cleaners,
}

const MUTATION: MethodFilter = MethodFilter::POST
    .or(MethodFilter::PUT)
    .or(MethodFilter::PATCH)
    .or(MethodFilter::DELETE);
pub const ROUTES: &[Route] = &[
    Route::new("/api/agents/skills", Timeout::Normal, || get(skill_list)),
    Route::new("/api/bots/avatars/{id}", Timeout::Normal, || {
        get(avatar_get)
    }),
    Route::new(
        "/api/bots/lifecycle/operations/{id}",
        Timeout::Normal,
        || get(operation),
    ),
    Route::new("/api/bots", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Create)
        })
    }),
    Route::new("/api/bots/update", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Profile)
        })
    }),
    Route::new("/api/bots/appearance", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Appearance)
        })
    }),
    Route::new("/api/bots/approval-mode", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Approval)
        })
    }),
    Route::new("/api/bots/model", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Model)
        })
    }),
    Route::new("/api/bots/policy", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Policy)
        })
    }),
    Route::new("/api/bots/archive", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Archive)
        })
    }),
    Route::new("/api/bots/avatars", Timeout::Normal, || {
        on(MUTATION, |s, c, f, method, i| {
            command(s, c, f, method, i, Action::Upload)
        })
    })
    .body_limit(15_000_000)
    .errors(http::errors::image_upload),
    Route::new("/api/bots/lifecycle/preview", Timeout::Normal, || {
        post(|s, c, f, method, i| command(s, c, f, method, i, Action::Preview))
    }),
    Route::new("/api/bots/lifecycle/execute", Timeout::Normal, || {
        post(|s, c, f, method, i| command(s, c, f, method, i, Action::Execute))
    }),
    Route::new("/api/bots/lifecycle/recheck", Timeout::Normal, || {
        get(unknown_objects).post(recheck)
    }),
];
fn user(ctx: &WorkspaceContext) -> Result<&str> {
    match ctx.principal() {
        Principal::User(id) if ctx.session().is_some() => Ok(id),
        _ => Err(CoreError::Forbidden),
    }
}
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}

async fn authorized_read(
    state: &AppState,
    ctx: &WorkspaceContext,
    method: &Method,
    action: Action,
    id: Option<&str>,
) -> Result<PgRead> {
    user(ctx)?;
    let mut tx = state.store()?.read(ctx).await?;
    let service = state.service::<Bots>()?;
    let access = service.reads.authorize_read(&mut tx, action, id).await?;
    access.check(action, method.as_str(), id)?;
    Ok(tx)
}

async fn skill_list(
    State(state): State<AppState>,
    method: Method,
    Required(ctx): Required<WorkspaceContext>,
) -> std::result::Result<Response, ApiError> {
    authorized_read(&state, &ctx, &method, Action::Skills, None).await?;
    Ok(ok(skills::builtins()))
}
async fn avatar_get(
    method: Method,
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyPath(id): LegacyPath<String>,
) -> std::result::Result<Response, ApiError> {
    let service = state.service::<Bots>()?;
    let (encoded, _) = authorized_read(&state, &ctx, &method, Action::Avatar, Some(&id))
        .await?
        .avatar_snapshot(&id)
        .await?
        .ok_or_else(|| error(404, "头像不存在"))?;
    let (mime, bytes) =
        tokio::task::spawn_blocking(move || avatar(&service.cipher.decrypt(&encoded)?))
            .await
            .map_err(|_| CoreError::Internal)??;
    Ok((
        [
            ("content-type", mime),
            ("cache-control", "private, max-age=31536000, immutable"),
            ("x-content-type-options", "nosniff"),
            ("vary", "Cookie, Authorization"),
        ],
        bytes,
    )
        .into_response())
}
async fn operation(
    method: Method,
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyPath(id): LegacyPath<String>,
) -> std::result::Result<Response, ApiError> {
    let op = authorized_read(&state, &ctx, &method, Action::Status, Some(&id))
        .await?
        .bot_operation(
            text(&json!(id), 100)?,
            state.service::<Bots>()?.reads.as_ref(),
        )
        .await?;
    Ok(ok(json!(op)))
}
async fn unknown_objects(
    State(state): State<AppState>,
    method: Method,
    Required(ctx): Required<WorkspaceContext>,
) -> std::result::Result<Response, ApiError> {
    let mut tx = authorized_read(&state, &ctx, &method, Action::Status, None).await?;
    Ok(ok(json!({"unknown":tx.unknown_bot_objects().await?})))
}
// Recheck unknown attempts or wake known unsent deletions.
// Omitting requestId scopes the check to independent avatar cleanups.
async fn recheck(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
    let id = input
        .value
        .get("requestId")
        .map(|v| text(v, 100))
        .transpose()?;
    let bots = state.service::<Bots>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    tx.lock_workflow().await?;
    bots.links
        .authorize(&mut tx, Action::Status, None)
        .await?
        .check(Action::Status, "POST", None)?;
    if let Some(action) = input.value.get("action") {
        if action != "close_unknown" || id.is_some() {
            return Err(CoreError::Invalid.into());
        }
        let attempt = Uuid::parse_str(text(&input.value["attemptId"], 36)?)
            .map_err(|_| CoreError::Invalid)?;
        tx.close_bot_object(attempt).await?;
        tx.commit().await?;
        return Ok(ok(json!({"status":"closed_unknown"})));
    }
    let scheduled = tx.recheck_bot_objects(id).await?;
    tx.commit().await?;
    Ok(ok(json!({"scheduled":scheduled})))
}

async fn command(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    method: Method,
    input: LegacyJson<Value>,
    action: Action,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
    let service = state.service::<Bots>()?;
    let hooks = service.links.as_ref();
    let store = state.store()?;
    if action == Action::Upload {
        authorized_read(&state, &ctx, &method, action, None).await?;
        let cipher = service.cipher.clone();
        let image = tokio::task::spawn_blocking(move || PreparedAvatar::new(&cipher, &input.value))
            .await
            .map_err(|_| CoreError::Internal)??;
        let mut tx = store.write(&ctx, &fence).await?;
        tx.lock_workflow().await?;
        hooks
            .authorize(&mut tx, action, None)
            .await?
            .check(action, method.as_str(), None)?;
        let reply = tx.upload_avatar(hooks, image).await?;
        tx.commit().await?;
        return Ok(ok(reply));
    }
    let data = &input.value;
    let target = match action {
        Action::Create | Action::Upload | Action::Execute => None,
        Action::Preview => data["botId"].as_str(),
        _ => data["id"].as_str(),
    };
    let history = if action == Action::Preview {
        let mut read = authorized_read(&state, &ctx, &method, action, target).await?;
        Some(read.bot_preview_history(text(&data["botId"], 100)?).await?)
    } else {
        None
    };
    let mut tx = store.write(&ctx, &fence).await?;
    // Authorizers may take row locks too. Always enter the shared queue first.
    tx.lock_workflow().await?;
    let access = hooks.authorize(&mut tx, action, target).await?;
    access.check(action, method.as_str(), target)?;
    let reply = match action {
        Action::Create => ok(json!({"id":tx.create_bot(hooks,data,false).await?})),
        Action::Profile
        | Action::Appearance
        | Action::Approval
        | Action::Policy
        | Action::Model => ok(tx
            .update_bot(hooks, &service.cipher, action, &access, data)
            .await?),
        Action::Preview => {
            let id = text(&data["botId"], 100)?;
            let kind = data["action"].as_str().unwrap_or_default();
            ok(json!(
                tx.preview_bot(
                    hooks,
                    &access,
                    kind,
                    id,
                    history.ok_or(CoreError::Internal)?
                )
                .await?
            ))
        }
        Action::Execute => {
            let request = text(&data["requestId"], 100)?;
            let preview = text(&data["previewId"], 100)?;
            let status = tx
                .execute_bot(hooks, &service.protection, request, preview, None)
                .await?;
            legacy(LegacyResponse {
                status: 202,
                body: json!(status),
            })
        }
        Action::Archive => {
            let id = text(&data["id"], 100)?;
            if let Some(ticket) = data.get("previewId") {
                let request = match data.get("requestId") {
                    Some(v) => text(v, 100)?.to_owned(),
                    None => Uuid::new_v4().to_string(),
                };
                tx.execute_bot(
                    hooks,
                    &service.protection,
                    &request,
                    text(ticket, 100)?,
                    Some(id),
                )
                .await?;
            } else {
                tx.archive_bot(
                    hooks,
                    &service.protection,
                    id,
                    data,
                    &Uuid::new_v4().to_string(),
                )
                .await?;
            }
            ok(json!({"ok":true}))
        }
        _ => return Err(CoreError::Invalid.into()),
    };
    tx.commit().await?;
    if matches!(action, Action::Archive | Action::Execute)
        && let Ok(wecom) = state.service::<crate::domains::wecom::Wecom>()
    {
        wecom.changed.notify_one();
    }
    Ok(reply)
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: SWEEP,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    wake_topics: &[SWEEP],
    run: |run| Box::pin(sweep(run)),
}];

async fn sweep(run: jobs::Run) -> Result<Option<Instant>> {
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    let bots = run.state.service::<Bots>()?;
    let store = run.state.store()?;
    let write = || store.write(&run.context, &run.fence);
    let mut tx = write().await?;
    if matches!(run.phase, jobs::Phase::Recover) {
        tx.bootstrap_bots(bots.links.as_ref()).await?;
        while tx.discard_old_bot_previews().await? {
            tx.commit().await?;
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            tx = write().await?;
        }
    }
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    let mut more = tx.recover_bot_objects().await?;
    tx.commit().await?;
    // Check for work without entering the workflow queue on idle wakeups.
    // next_cleanup rechecks eligibility under the workflow lock.
    let pending = store.read(&run.context).await?.bot_cleanup_due().await?;
    for step in 0..if pending { 16 } else { 0 } {
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = write().await?;
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let Some(work) = tx.next_cleanup().await? else {
            break;
        };
        more |= step == 15;
        // A deferred FK can also fail at commit. In either case advance
        // only from the exact page we claimed, in an independent transaction.
        let result = async {
            tx.clean_bot(&bots.cleaners, &work).await?;
            tx.commit().await?;
            Ok::<_, CoreError>(())
        }
        .await;
        if let Err(error) = result {
            if error == CoreError::StaleFence {
                return Err(error);
            }
            let reason = match error {
                CoreError::Busy => "busy",
                CoreError::Conflict => "conflict",
                CoreError::MissingService => "missing service",
                _ => "cleanup failed",
            };
            eprintln!("WARN: bots.lifecycle deferred page ({reason})");
            let mut retry = write().await?;
            retry.retry_cleanup(&work).await?;
            retry.commit().await?;
        }
        tokio::task::yield_now().await;
    }
    // Check at most one unknown object per wakeup. Do not block unrelated
    // sends on a missing or inconclusive storage receipt.
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    let mut tx = write().await?;
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    let probe = tx.claim_bot_probe().await?;
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    tx.commit().await?;
    if let Some((probe, elapsed)) = probe {
        if run.stop.is_cancelled() {
            let mut undo = write().await?;
            undo.release_unstarted_bot_probe(&probe).await?;
            undo.commit().await?;
            return Ok(None);
        }
        let a = &probe.attempt;
        if let Ok(Ok(result)) = tokio::time::timeout(
            Duration::from_secs(5),
            bots.objects
                .check_delete(&probe.key, &a.payload_ref, a.attempt_id),
        )
        .await
            && result != Deleted::Unknown
        {
            let observed = if result == Deleted::Present {
                ObjectResult::Present {
                    claim: &probe,
                    elapsed,
                    links: bots.links.as_ref(),
                }
            } else {
                ObjectResult::Finished(&probe, result)
            };
            store
                .register_result(&run.context, &run.fence, &observed)
                .await?;
        }
        more = true;
    }
    for _ in 0..16 {
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = write().await?;
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let started = Instant::now();
        let Some(attempt) = tx.claim_bot_object().await? else {
            break;
        };
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let token = attempt.payload_ref.clone();
        // No committed claim or reservation if the last reference check fails.
        let claim = match tx
            .start_bot_object(bots.links.as_ref(), attempt, &run.stop)
            .await
        {
            Ok(claim) => claim,
            Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
            Err(_) if run.stop.is_cancelled() => return Ok(None),
            Err(_) => {
                drop(tx);
                let mut retry = write().await?;
                retry.defer_bot_check(&token).await?;
                retry.commit().await?;
                eprintln!("WARN: bots.lifecycle deferred object reference check");
                more = true;
                continue;
            }
        };
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        tx.commit().await?;
        if let Some(claim) = claim {
            if let Err(error) = store.validate(&run.context, &run.fence).await {
                if error != CoreError::StaleFence {
                    let mut undo = write().await?;
                    undo.finish_bot_object(&claim, Deleted::NotExecuted).await?;
                    undo.commit().await?;
                }
                return Err(error);
            }
            if run.stop.is_cancelled() || started.elapsed() >= Duration::from_secs(30) {
                let mut undo = write().await?;
                undo.finish_bot_object(&claim, Deleted::NotExecuted).await?;
                undo.commit().await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                continue;
            }
            // Once dispatched, drain the receipt even if shutdown starts.
            let result = tokio::time::timeout(
                Duration::from_secs(30),
                bots.objects.delete(
                    &claim.key,
                    &claim.attempt.payload_ref,
                    claim.attempt.attempt_id,
                ),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(Deleted::Unknown);
            store
                .register_result(
                    &run.context,
                    &run.fence,
                    &ObjectResult::Finished(&claim, result),
                )
                .await?;
        }
        more = true;
    }
    if run.stop.is_cancelled() {
        return Ok(None);
    }
    Ok(Some(
        Instant::now()
            + if more {
                Duration::from_millis(5)
            } else {
                Duration::from_secs(15)
            },
    ))
}
#[cfg(test)]
mod tests;
