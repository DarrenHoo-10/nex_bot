use crate::http::{self, ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{approvals::*, vault::VaultKey},
};
use core_store::{
    Store, WriteTx,
    domains::approvals::{Auto, ReviewResult},
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

pub struct Execution(pub Box<dyn Runtime<PgWrite>>);
/// Read-only settings need model selection, but never execute a review.
pub trait Availability: Send + Sync {
    fn check<'a>(&'a self, tx: &'a mut PgRead, selection: &'a Value) -> Pending<'a, bool>;
}
pub struct SettingsModel(pub Box<dyn Availability>);
pub struct Reviews {
    pub reviewer: Box<dyn Reviewer<PgWrite>>,
    pub model: Box<dyn CompletionPort>,
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/approvals", Timeout::Normal, || {
        post(decide).put(decide).patch(decide).delete(decide)
    }),
    Route::new("/api/approvals/revoke", Timeout::Normal, || {
        post(decide).put(decide).patch(decide).delete(decide)
    }),
    Route::new("/api/cli-agents/auto-approval", Timeout::Normal, || {
        get(settings).put(save)
    })
    .errors(http::errors::cli),
    Route::new(
        "/api/cli-agents/auto-approval/history",
        Timeout::Normal,
        || get(history),
    )
    .errors(http::errors::cli),
];
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn decide(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(f): Required<WriteFence>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let session = owner(&ctx)?;
    let runtime = state.service::<Execution>()?;
    let mut tx = state.store()?.write(&ctx, &f).await?;
    if path.as_str().ends_with("/revoke") {
        tx.revoke_rule(
            &*runtime.0,
            text(&input.value["id"], 100)?,
            text(&input.value["botId"], 100)?,
        )
        .await?;
    } else {
        let d = Decision::parse(&input.value, session)?;
        if tx.close_unprovable_approval(&*runtime.0, &d).await? {
            tx.commit().await?;
            return Err(invalid("原审批已关闭，请重新发起操作").into());
        }
        tx.decide_approval(&*runtime.0, &d).await?;
    }
    tx.commit().await?;
    Ok(ok(json!({"ok":true})))
}
async fn settings(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let mut tx = state.store()?.read(&ctx).await?;
    let key = state.service::<VaultKey>()?;
    let mut v = tx.approval_config(&key).await?;
    let available = state
        .service::<SettingsModel>()?
        .0
        .check(&mut tx, &v["selection"])
        .await?;
    v["available"] = json!(available);
    Ok(ok(v))
}
async fn history(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let key = state.service::<VaultKey>()?;
    Ok(ok(Value::Array(
        state
            .store()?
            .read(&ctx)
            .await?
            .approval_history(&key)
            .await?,
    )))
}
async fn save(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(f): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let mut tx = state.store()?.write(&ctx, &f).await?;
    let key = state.service::<VaultKey>()?;
    let runtime = state.service::<Execution>()?;
    let reviews = state.service::<Reviews>()?;
    let auto = Auto {
        key: &key,
        runtime: &*runtime.0,
        reviewer: &*reviews.reviewer,
    };
    let settings = tx.save_approval_config(&auto, &input.value).await?;
    tx.commit().await?;
    Ok(ok(settings))
}

pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "approvals.expire",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::ExactDue,
        stop: jobs::Stop::Cancel,
        wake_topics: &["approvals.expire"],
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<Execution>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let delay = tx.expire_approvals(&*port.0).await?;
                tx.commit().await?;
                Ok(Some(Instant::now() + Duration::from_millis(delay)))
            })
        },
    },
    jobs::Job {
        name: REVIEW,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[REVIEW, core_store::postgres::topics::OUTBOX],
        run: |run| Box::pin(run_reviews(run)),
    },
];
async fn run_reviews(run: jobs::Run) -> core_domain::Result<Option<Instant>> {
    use futures_util::{StreamExt, stream};
    let store = run.state.store()?;
    let (released, attempts, full) = {
        let _permit = jobs::acquire_db_permit(&run.state, REVIEW, &store.revoked()).await?;
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = store.write(&run.context, &run.fence).await?;
        let restart = matches!(run.phase, jobs::Phase::Recover);
        let released = tx.recover_reviews(restart).await?;
        if run.stop.is_cancelled() {
            return Ok(None);
        }
        let attempts = tx.claim_due(REVIEW, 12).await?;
        let full = attempts.len() == 12;
        tx.commit().await?;
        (released, attempts, full)
    };
    let hub = run.state.optional_service::<super::cli_sessions::Hub>();
    if let Some(h) = &hub {
        for key in released {
            let _ = h.publish_review_requests(&key).await;
        }
    }
    if !attempts.is_empty() {
        let key = run.state.service::<VaultKey>()?;
        let runtime = run.state.service::<Execution>()?;
        let reviews = run.state.service::<Reviews>()?;
        let auto = &Auto {
            key: &key,
            runtime: &*runtime.0,
            reviewer: &*reviews.reviewer,
        };
        let process = |attempt: core_store::postgres::Attempt| async {
            let attempt = attempt;
            let mut tx = store.write(&run.context, &run.fence).await?;
            if run.stop.is_cancelled() {
                return Ok(());
            }
            let session = tx.review_session(&attempt.payload_ref).await?;
            let job = match tx.start_review(auto, &attempt).await {
                Ok(job) => job,
                Err(e @ core_domain::CoreError::StaleFence) => return Err(e),
                Err(e) => {
                    drop(tx);
                    let mut release = store.write(&run.context, &run.fence).await?;
                    release
                        .abandon_review_claim(&attempt, matches!(e, core_domain::CoreError::Busy))
                        .await?;
                    release.commit().await?;
                    return Err(e);
                }
            };
            if job.is_some() && run.stop.is_cancelled() {
                return Ok(());
            }
            tx.commit().await?;
            if let Some(mut job) = job {
                if run.stop.is_cancelled() {
                    let mut release = store.write(&run.context, &run.fence).await?;
                    release.cancel_unsent_review(&attempt).await?;
                    return release.commit().await.map(|_| ());
                }
                let until = Instant::now() + job.timeout;
                // Authorization may require G. Never wait for it with a transaction open.
                let check = || async {
                    matches!(
                        tokio::time::timeout_at(
                            until,
                            reviews.reviewer.authorized(&run.context, &job.review)
                        )
                        .await,
                        Ok(Ok(()))
                    )
                };
                if !check().await || run.stop.is_cancelled() {
                    let mut release = store.write(&run.context, &run.fence).await?;
                    release.cancel_unsent_review(&attempt).await?;
                    release.commit().await?;
                    if let (Some(h), Some(key)) = (&hub, session) {
                        let _ = h.publish_review_requests(&key).await;
                    }
                    return Ok(());
                }
                let response = tokio::time::timeout_at(until, reviews.model.complete(&job.prompt))
                    .await
                    .ok()
                    .and_then(Result::ok);
                job.revoked = response.is_some() && !check().await;
                let prepared = match store.read(&run.context).await {
                    Ok(mut snapshot) => snapshot.prepare_vault_masks(auto.key).await.ok(),
                    Err(core_domain::CoreError::StaleFence) => {
                        return Err(core_domain::CoreError::StaleFence);
                    }
                    Err(_) => None,
                };
                let record = ReviewResult {
                    auto,
                    attempt: &attempt,
                    job: &job,
                    response: response.as_ref(),
                    prepared: prepared.as_ref(),
                };
                // An exhausted registration leaves the original in-flight record
                // for recover_reviews. Never call the model to obtain a replay.
                store
                    .register_result(&run.context, &run.fence, &record)
                    .await?;
                if let Some(h) = &hub
                    && matches!(&job.review.origin, Origin::Cli(_))
                {
                    // Only the producer of this model response may flush a
                    // committed D25 reservation. Recovery never sends it.
                    let _ = h.flush_review(&job.review).await;
                }
            }
            if let (Some(h), Some(key)) = (&hub, session) {
                let _ = h.publish_review_requests(&key).await;
            }
            Ok::<(), core_domain::CoreError>(())
        };
        let results = stream::iter(attempts)
            .map(process)
            .buffer_unordered(12)
            .collect::<Vec<_>>()
            .await;
        for r in results {
            r?
        }
    }
    Ok(Some(
        Instant::now() + Duration::from_millis(if full { 1 } else { 5000 }),
    ))
}

#[cfg(test)]
mod tests;
