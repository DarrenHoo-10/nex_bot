use crate::http::{
    self, ApiError, AppState, LegacyPath, LegacyQuery, Required, Route, Timeout, VaultJson, jobs,
    legacy,
};
use axum::{
    extract::{MatchedPath, State},
    http::Method,
    response::Response,
    routing::{MethodRouter, get, post},
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::vault::{self, Identity, VaultKey},
};
use core_store::{
    Store, WriteTx,
    domains::vault::{Audit, Decision, Edit},
    postgres::PgWrite,
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

const fn route(path: &'static str, methods: fn() -> MethodRouter<AppState>) -> Route {
    Route::new(path, Timeout::Normal, methods)
        .body_limit(64000)
        .csrf(http::Csrf::SameSite("无效的跨站请求"))
        .errors(http::errors::vault)
}
pub const ROUTES: &[Route] = &[
    route("/api/secrets", || get(list)),
    route("/api/secrets/{id}", || {
        get(detail).patch(change).delete(change)
    }),
    route("/api/secrets/{id}/restore", || post(change)),
    route("/api/secrets/{id}/reveal-ticket", || post(ticket)),
    route("/api/secret-requests/{id}/submit", || post(change)),
    route("/api/secret-requests/{id}/dismiss", || post(change)),
    route("/api/secret-requests/{id}/reveal", || post(change)),
];
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn authorize(
    state: &AppState,
    ctx: &WorkspaceContext,
) -> core_domain::Result<(String, Option<String>)> {
    vault::owner(ctx, false)?;
    let info = state.service::<Identity>()?.0.verify(ctx).await?;
    Ok((vault::owner(ctx, info.finance)?.into(), info.device))
}
type Query = LegacyQuery<HashMap<String, String>>;
async fn list(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyQuery(q): Query,
) -> Result<Response, ApiError> {
    authorize(&state, &ctx).await?;
    Ok(ok(state
        .store()?
        .read(&ctx)
        .await?
        .vault_list(
            q.get("q")
                .or_else(|| q.get("query"))
                .map_or("", String::as_str),
        )
        .await?))
}
async fn detail(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyPath(id): LegacyPath<String>,
) -> Result<Response, ApiError> {
    authorize(&state, &ctx).await?;
    Ok(ok(state
        .store()?
        .read(&ctx)
        .await?
        .vault_detail(&id)
        .await?))
}
async fn ticket(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    LegacyPath(id): LegacyPath<String>,
) -> Result<Response, ApiError> {
    authorize(&state, &ctx).await?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let issued = tx.vault_issue("user", true, &json!({"itemId":id})).await?;
    tx.commit().await?;
    Ok(ok(
        json!({"requestId":issued["requestId"],"card":issued["card"]}),
    ))
}
#[allow(clippy::too_many_arguments)]
async fn change(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    LegacyPath(id): LegacyPath<String>,
    LegacyQuery(q): Query,
    method: Method,
    path: MatchedPath,
    input: VaultJson<Value>,
) -> Result<Response, ApiError> {
    let (session, device) = authorize(&state, &ctx).await?;
    let key = state.service::<VaultKey>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let mut body = input.value;
    let is_secret_item = path.as_str().starts_with("/api/secrets/");
    let mut cli_target = None;
    let result = if is_secret_item {
        let op = match method {
            Method::PATCH => Edit::Patch,
            Method::DELETE => {
                if body.get("expectedVersion").is_none()
                    && let Some(s) = q.get("expectedVersion")
                {
                    body["expectedVersion"] = json!(s.trim().parse::<f64>().ok())
                }
                Edit::Delete
            }
            _ => Edit::Restore,
        };
        tx.vault_edit(
            &key,
            &id,
            op,
            &body,
            &Audit::app(&format!("user:{session}"), None),
        )
        .await?
    } else {
        let op = match path.as_str().rsplit('/').next() {
            Some("submit") => Decision::Submit,
            Some("dismiss") => Decision::Dismiss,
            _ => Decision::Reveal,
        };
        let out = tx
            .vault_decide(&key, &id, op, &body, &session, device.as_deref())
            .await?;
        cli_target = tx.vault_cli_target(&id).await?;
        out
    };
    tx.commit().await?;
    if let Some(hub) = state.optional_service::<crate::domains::cli_sessions::Hub>() {
        if let Some((session_key, cli_request_id)) = cli_target {
            let _ = hub
                .notify_vault_cli_resolved(&session_key, &cli_request_id, "nexbot")
                .await;
        } else if is_secret_item {
            let _ = hub.sync_vault_cli_requests().await;
        }
    }
    Ok(ok(result))
}
pub struct Wakeups(pub Box<dyn vault::Wake<PgWrite>>);
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "vault.purge",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["vault.purge"],
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx.vault_purge().await?;
                tx.commit().await?;
                Ok(Some(
                    tokio::time::Instant::now()
                        + Duration::from_millis(if more { 1 } else { 600000 }),
                ))
            })
        },
    },
    jobs::Job {
        name: "vault.wake",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["vault.wake"],
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<Wakeups>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let delay = tx.vault_drain(port.0.as_ref()).await?;
                tx.commit().await?;
                Ok(Some(
                    tokio::time::Instant::now() + Duration::from_millis(delay as u64),
                ))
            })
        },
    },
];
pub mod nex;
