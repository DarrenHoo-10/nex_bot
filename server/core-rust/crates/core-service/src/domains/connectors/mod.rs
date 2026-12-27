use crate::http::{
    ApiError, AppState, BoundedBody, Csrf, LegacyJson, LegacyPath, LegacyQuery, Required, Route,
    Timeout, jobs, legacy,
};
use axum::{
    extract::{MatchedPath, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        connectors::{
            provider::{self, Transport},
            *,
        },
        todos::Pending,
        vault::VaultKey,
    },
};
use core_store::{
    Store, WriteTx,
    domains::connectors::{HookAnswer, Services, SessionVerification},
    postgres::{Attempt, PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
mod call;
mod transport;
mod worker;
pub use call::AssistantCall;
pub use worker::JOBS;
pub struct Connectors {
    pub config: Config,
    pub port: Box<dyn Runtime<PgWrite, PgRead>>,
    pub transport: Box<dyn Transport>,
}
impl Connectors {
    /// Construct the workspace service with the production HTTP transport.
    pub fn new(config: Config, port: Box<dyn Runtime<PgWrite, PgRead>>) -> Self {
        Self {
            config,
            port,
            transport: Box::new(transport::Http::default()),
        }
    }

    fn services<'a>(&'a self, key: &'a VaultKey) -> Services<'a> {
        Services {
            port: &*self.port,
            key,
            config: &self.config,
        }
    }
}
const fn change(path: &'static str) -> Route {
    Route::new(path, Timeout::Long, || {
        post(write).put(write).patch(write).delete(write)
    })
    .csrf(Csrf::Json("Invalid connector request"))
}
pub const ROUTES: &[Route] = &[
    change("/api/connectors/oauth/start"),
    change("/api/connectors/oauth/cancel"),
    change("/api/connectors/save"),
    change("/api/connectors/test"),
    change("/api/connectors/grant"),
    change("/api/connectors/toggle"),
    change("/api/connectors/delete"),
    Route::new("/api/connector-monitors/list", Timeout::Normal, || {
        post(list).put(list).patch(list).delete(list)
    })
    .csrf(Csrf::Json("Invalid connector request"))
    .authenticate_only(),
    change("/api/connector-monitors/save"),
    change("/api/connector-monitors/toggle"),
    change("/api/connector-monitors/delete"),
    Route::new("/api/connectors/oauth/status", Timeout::Normal, || {
        get(status)
    })
    .authenticate_only(),
    Route::new(
        "/api/connectors/oauth/google/callback",
        Timeout::Long,
        || get(callback),
    )
    .write(),
    Route::new(
        "/api/connectors/oauth/github/callback",
        Timeout::Long,
        || get(callback),
    )
    .write(),
    Route::new("/hooks/github/{monitor}", Timeout::Normal, || post(hook))
        .write()
        .errors(hook_error),
];
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn wait(state: &AppState, ctx: &WorkspaceContext, ticket: &str) -> Result<Value> {
    let until = Instant::now() + Duration::from_secs(55);
    let mut notices = state.store()?.subscribe();
    loop {
        let read = async {
            state
                .store()?
                .read(ctx)
                .await?
                .connector_result(ticket)
                .await
        };
        match read.await {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => {}
            Err(CoreError::Busy) if Instant::now() < until => {}
            Err(e) => return Err(e),
        }
        if Instant::now() >= until {
            return Err(CoreError::Timeout);
        }
        tokio::select! {_=sleep(Duration::from_millis(300))=>{},_=state.shutdown.cancelled()=>return Err(CoreError::StaleFence),_=notices.recv()=>{}}
    }
}
async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(f): Required<WriteFence>,
    path: MatchedPath,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx)?;
    let port = state.service::<Connectors>()?;
    let key = state.service::<VaultKey>()?;
    let svc = port.services(&key);
    let data = &input.value;
    if let Some(action) = path.as_str().strip_prefix("/api/connector-monitors/") {
        let mut tx = state.store()?.write(&ctx, &f).await?;
        let answer = tx.monitor_command(&svc, action, data).await?;
        tx.commit().await?;
        return Ok(ok(answer));
    }
    let action = path
        .as_str()
        .strip_prefix("/api/connectors/")
        .ok_or(CoreError::Invalid)?;
    if action == "save"
        && state
            .store()?
            .read(&ctx)
            .await?
            .connector_needs_dns(data)
            .await?
    {
        let url = connector_url(&data["url"], svc.config.allow_private)?;
        timeout(
            Duration::from_secs(10),
            connector_addresses(&*port.transport, &url, svc.config.allow_private),
        )
        .await
        .map_err(|_| CoreError::Timeout)??;
    }
    let mut refreshed = false;
    loop {
        let mut tx = state.store()?.write(&ctx, &f).await?;
        let answer = tx
            .connector_command(
                &svc,
                if refreshed { "test-refreshed" } else { action },
                data,
            )
            .await?;
        tx.commit().await?;
        let refresh = match answer {
            Answer::Done(v) => {
                if action == "test"
                    && let Some(target) = v.get("__financeTest").and_then(Value::as_object)
                    && let (Some(id), Some(version)) = (
                        target.get("id").and_then(Value::as_str),
                        target.get("version").and_then(Value::as_i64),
                    )
                {
                    return Ok(ok(crate::domains::finance::test_connector(
                        &state, &ctx, &f, id, version,
                    )
                    .await?));
                }
                return Ok(ok(v));
            }
            Answer::Pending(id) => {
                let v = wait(&state, &ctx, &id).await?;
                if let Some(ticket) = v["refresh"].as_str() {
                    ticket.into()
                } else {
                    return Ok(ok(v));
                }
            }
            Answer::Refresh(id) => id,
        };
        if refreshed {
            return Err(core_domain::domains::todos::invalid(GMAIL_AUTH).into());
        }
        wait(&state, &ctx, &refresh).await?;
        refreshed = true;
    }
}
async fn status(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    LegacyQuery(data): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx)?;
    let port = state.service::<Connectors>()?;
    let key = state.service::<VaultKey>()?;
    let value = state
        .store()?
        .read(&ctx)
        .await?
        .connector_status(&port.services(&key), &data)
        .await?;
    Ok(ok(value))
}
async fn list(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    _: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx)?;
    let port = state.service::<Connectors>()?;
    let key = state.service::<VaultKey>()?;
    let value = state
        .store()?
        .read(&ctx)
        .await?
        .connector_monitors(&port.services(&key))
        .await?;
    Ok(ok(value))
}
fn transient(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::Busy
            | CoreError::Timeout
            | CoreError::StaleFence
            | CoreError::Legacy { status: 503, .. }
    )
}
fn hook_error(error: CoreError) -> Response {
    if transient(&error) {
        return legacy(LegacyResponse {
            status: 503,
            body: json!({"accepted":false,"reason":"webhook failure"}),
        });
    }
    crate::http::errors::github(error)
}
async fn callback(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(f): Required<WriteFence>,
    path: MatchedPath,
    RawQuery(raw): RawQuery,
) -> Response {
    let p = if path.as_str().contains("/google/") {
        "gmail"
    } else {
        "github"
    };
    let result: Result<bool> = async {
        let port = state.service::<Connectors>()?;
        let key = state.service::<VaultKey>()?;
        let query = callback_query(raw.as_deref().unwrap_or(""));
        let mut verified = state
            .store()?
            .read(&ctx)
            .await?
            .connector_callback_session(p, &query)
            .await?;
        // Retain the one-time code while G restarts. There is no active W
        // transaction here and no third-party request in the retry loop.
        recheck(&mut verified, &ctx, &*port.port).await?;
        let mut tx = state.store()?.write(&ctx, &f).await?;
        let ticket = tx
            .connector_callback(&port.services(&key), &verified, p, &query)
            .await?;
        tx.commit().await?;
        if let Some(id) = ticket {
            Ok(wait(&state, &ctx, &id).await?["ok"] == true)
        } else {
            Ok(false)
        }
    }
    .await;
    let busy = result.as_ref().is_err_and(transient);
    let good = result.unwrap_or(false);
    (
        if busy {
            StatusCode::SERVICE_UNAVAILABLE
        } else if good {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        },
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html(p, good),
    )
        .into_response()
}
const RECHECK: Duration = Duration::from_secs(13);
async fn recheck(
    verified: &mut SessionVerification,
    ctx: &WorkspaceContext,
    port: &dyn Runtime<PgWrite, PgRead>,
) -> Result<()> {
    timeout(RECHECK, async {
        let mut delay = Duration::from_millis(200);
        loop {
            match verified.recheck(ctx, port).await {
                Err(CoreError::Busy | CoreError::Timeout) => {
                    sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                other => return other,
            }
        }
    })
    .await
    .map_err(|_| CoreError::Busy)?
}
fn reject(reason: &str) -> Response {
    let status = match reason {
        "unknown monitor" => 404,
        "bad signature" | "missing signature" => 401,
        "payload too large" => 413,
        _ => 400,
    };
    legacy(LegacyResponse {
        status,
        body: json!({"accepted":false,"reason":reason}),
    })
}
async fn hook(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(f): Required<WriteFence>,
    LegacyPath(m): LegacyPath<String>,
    h: HeaderMap,
    body: BoundedBody,
) -> Response {
    let result: Result<Response> = async {
        if m.trim().is_empty() || m.len() > 100 {
            return Ok(reject("webhook failure"));
        }
        if !state.store()?.read(&ctx).await?.known_hook(&m).await? {
            return Ok(reject("unknown monitor"));
        }
        let bytes = match body.read().await {
            Ok(b) => b,
            Err(ApiError(CoreError::TooLarge)) => return Ok(reject("payload too large")),
            Err(e) => return Err(e.0),
        };
        let field = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
        let request = monitor::Hook {
            monitor: &m,
            event: field("x-github-event"),
            delivery: field("x-github-delivery"),
            hook: field("x-github-hook-id").parse().ok().filter(|n| *n != 0),
            signature: field("x-hub-signature-256"),
            form: field("content-type")
                .split(';')
                .next()
                .is_some_and(|s| s.trim() == "application/x-www-form-urlencoded"),
            raw: &bytes,
        };
        let port = state.service::<Connectors>()?;
        let key = state.service::<VaultKey>()?;
        for attempt in 0..=1 {
            let mut tx = state.store()?.write(&ctx, &f).await?;
            let outcome = tx.github_hook(&port.services(&key), &request).await?;
            if attempt == 1 && matches!(outcome, HookAnswer::Identify(_)) {
                return Err(CoreError::Busy);
            }
            tx.commit().await?;
            match outcome {
                HookAnswer::Reply(Ok(body)) => {
                    return Ok(legacy(LegacyResponse { status: 202, body }));
                }
                HookAnswer::Reply(Err(reason)) => return Ok(reject(reason)),
                HookAnswer::Identify(ticket) => {
                    wait(&state, &ctx, &ticket)
                        .await
                        .map_err(|_| CoreError::Busy)?;
                }
            }
        }
        Err(CoreError::Busy)
    }
    .await;
    result.unwrap_or_else(hook_error)
}

#[cfg(test)]
mod tests;
